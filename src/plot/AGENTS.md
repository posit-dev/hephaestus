# src/plot/AGENTS.md

The high-level plot API: typed columnar data, named scales, geoms that consume them, and the `PlotComposition` orchestrator that wires the whole thing into the layout from `composition/`. Layered on top of the low-level `SceneBuilder` surface.

## What this module does

A **plot** is a per-patch unit of state that binds channel names (`"x"`, `"y"`, `"color"`, etc.) to scale names and holds a list of geoms. Multiple plots share a single `ScaleRegistry`, so two plots that bind their `"x"` to `"time"` use the same configured scale — change the domain once, both update.

The canonical user-facing surface is **`PlotComposition`** (in `composition.rs`). It owns the layout shape, the scale registry, and a `HashMap<String, Plot>` of attached plots. `view.render(scene, size, dpi)` is the single entry point: the orchestrator rebuilds the composition fresh on every render with each plot's chrome wired into anatomical slots, solves the layout, and drives each plot's draw passes in the order the layering rules ask for.

For tests and one-off renders, `Plot` is independently usable with a hand-built `ScaleRegistry` and a manually constructed `Composition`.

## Subdirectories

- **`geom/`** — vectorised drawing primitives (`PointGeom`, `LineGeom`, `PolygonGeom`, `RectGeom`, `EllipseGeom`, `SegmentGeom`, `WedgeGeom`, `ImageGeom`, plus `TextGeom` / `TextFitGeom` / `TextPathGeom`). See `src/plot/geom/AGENTS.md`.
- **`chrome/`** — axis and legend rendering. The scale layer (in `crate::scales`) defines what to draw; this module draws it against `SceneBuilder`.

## Scale bundle and re-export shims

- **`scale/`** — hephaestus's own `Scale` bundle, `ScaleRegistry`, and the ggplot-style constructors (`scale::continuous(...)`, `scale::binned(...)`, …) in `scale/constructors.rs`. Hephaestus-only: none of it ships in the `zygos` scales crate. The module also re-exports `crate::scales::*`, so `crate::plot::scale::*` resolves both the bundle and the underlying enums / free functions.
  - **Reversal is one flag, uniform across families.** `with_direction(Direction::Reversed)` / `set_direction` mirror the normalised fraction (or the domain index) before the output range is consulted, so the same flag flips a position axis, a palette and a colorbar's ramp. It is not expressed as a backwards domain — see the `Direction` convention in `../zygos/AGENTS.md` for why, and for what it means for breaks, band offsets and legend order.
  - **Break control is symmetric across majors and minors.** `BreaksSpec` (`with_breaks` / `with_breaks_labeled` / `with_interval` / `with_temporal_interval`) pins majors; `MinorBreaksSpec` (`with_minor_breaks` / `with_minor_count` / `with_minor_interval` / `with_minor_temporal_interval`) pins minors. The two are independent — pinned majors still get automatic minors and vice versa — and a spec whose variant doesn't fit the scale type falls back to the automatic algorithm rather than panicking. Automatic minors do follow a pinned major *interval* where the majors define what there is to subdivide: on a temporal scale, `with_temporal_interval` drives the minors through `derive_minor_interval`, so quarterly majors get monthly minors regardless of the tick target. Interval-derived minors skip positions that already carry a major, matching what the automatic algorithms do (log minors skip the decade powers, calendar minors skip the aligned major).
- **`value.rs`** — pure re-export of `crate::scales::value::*`.

The algorithms `Scale` delegates to live in [`crate::scales`]; see `../zygos/AGENTS.md`.

## Core types (this folder, not in subdirectories)

- **`PlotComposition`** (`composition.rs`) — the orchestrator. Construct with `PlotComposition::new(&composition)`; register scales with `add_scale("name", scale)`; attach plots with `with_plot(plot)` / `attach_plot(plot)`. Composition-level chrome — a title / subtitle / caption, shared axis titles, and legends that serve every facet — is set directly on it (`title`, `axis_title`, `add_legend`), mirroring the same methods on `Plot`. Mutations flow through closures (`view.update_scale("time", |s| ...)`, `view.update_plot("price", |p| ...)`) so dirty-tracking stays accurate. The dirty model is conservative: any mutation flips `layout_dirty` and the next `render` re-solves. Per-plot / per-scale dirty bits are plumbed but only used by v1.5+ partial-repaint heuristics.
- **`Plot`** (`plot.rs`) — bound to a patch id. Stores channel → scale-name bindings, geom list (`Vec<(GeomId, Box<dyn Geom>)>`), chrome text (title / subtitle / caption / axis titles), a `ShapeRegistry` and an `ImageRegistry`. Lifecycle methods used by the orchestrator: `wire(patch, registry, dpi)` (drop chrome cells + panel into named slots; full version is `text`-gated, `wire_panel` is always available), then the draw passes — `draw_patch_background_into`, `draw_panel_chrome_into`, `draw_frame_into`, `draw_geoms_into`, `draw_labels_into`. `draw_into` runs all five in order.
- **`Table`** (`table/`) — a table bound to a named patch: a grid of positioned `TableCell`s (row, col, spans, `TableCellKind`, pre-formatted text) the **caller arranges** — hephaestus owns no arrangement logic, the way ggsql's HTML writer just iterates a solved `TableLayout`. Styling is kind-driven (a column label is a `ColumnLabel` cell, not "whatever's in row 0"); columns and rows can be *blessed* with structural metadata (`TableColumn.role`, `TableRow.role` — inert at render time, for consumers and future sticky-row/column behavior — and `TableRow.group`, the one blessing a render reads: rows sharing a group tag draw the `row_group` rule at their boundaries). Attached to a `PlotComposition` via `with_table` / `attach_table` (one per patch); `wire_panel` validates the grid (spans, overlaps) and drops a measured cell into `Slot::Panel`, and `draw_into` solves a private inner `layout::Grid` of `Auto` / `Fixed` tracks at the panel's width and paints backgrounds, rules and cell text — all styled from the resolved `TableTheme`, nothing hard-coded. Rules are region boxes (`TableRules`, see `plot/theme/AGENTS.md`): each cell kind maps to a region (`header` / `labels` / `stub` / `body` / `summary` / `grand_summary` / `footer` / `all`), interiors claim same-region edges and per-side frames claim region boundaries, so blocks box themselves wherever the caller places them. `TableTheme::halign` / `valign` anchor the solved table within an oversized panel (a no-op when the panel is content-sized), and `PlotComposition::natural_size(dpi)` reports the composition's intrinsic minimum size through the same wiring render uses — exact for table compositions, a floor for plot panels — so writers can shrink-wrap the canvas: `view.render(scene, view.natural_size(dpi), dpi)`. Cell aesthetics are per-cell values in plot-layer form: `TableCell::fixed` / `scaled` bind a `TableScaledAesthetic` to a `CellAesthetic::Raw(Value)` (output-space, scale-bypassing) or `CellAesthetic::Scaled(Value, scale_name)` (mapped through the composition's `ScaleRegistry` like a geom channel), one layer above the structural theme. Mirrors ggsql's writer-agnostic table IR, so a `TABULATE` layout maps onto it cell-for-cell.
- **`GeomId`** — opaque handle returned by `Plot::add_geom`; used with `Plot::update_geom` / `remove_geom`.
- **`KeyIndex`** / **`diff_columns`** / **`diff_positional`** (`diff.rs`) — key-based columnar diff producing `(enter: Vec<usize>, update: Vec<(prev_idx, new_idx)>, exit: Vec<Value>)` for identity-preserving animation.
- **`ImageRegistry`** (re-exported from `crate::image_registry`) — the name → `brush::Image` map `ImageGeom` resolves its `"image"` channel against, and markdown `![](…)` tags with it. At the crate root rather than under `plot/` because `text::rich` resolves image tags while shaping and must not import from `plot/` — the same reason `linetype` and `style_vocab` sit there. `plot::ImageRegistry` and `plot::image_registry` still resolve.

  `Plot` owns one behind an `Arc` (`image_registry` / `image_registry_ref` / `image_registry_mut` / `set_image_registry`) and threads it into `GeomContext::images` **and** into every markdown chrome slot — break labels, strip labels, titles, axis titles, legend text. `PlotComposition` owns a second one with the same four accessors, for its own chrome; a plot's chrome reads its plot's register and the composition's reads the composition's, with no fallback between them. `GeomContext::new` defaults to `ImageRegistry::shared_empty()`, so a context nobody handed a register to still resolves locations but finds no registered names.

  A name the register does not hold is read as a location and cached there, so `resolve` (not `get`) is what a draw path calls. That is also what the document writer embeds, which is how a figure whose title holds `![](logo.png)` survives being rebuilt in a browser.
- **`ValidationIssue`** — issue returned by composition / plot validation.

(`Value` / `DataColumn` / `Date` / `DateTime` / `Time` / `Duration` / `LinetypeStep` live in `crate::scales::value` — moved alongside `Scale` since they're the data the scales operate on.)

## diff.rs — semantics

- **Variant-strict.** A `Date(1)` and a `Number(1.0)` are distinct keys even though both project to f64 `1.0`. `DataColumn::key_eq_at` / `key_hash_at` handle the variant tag.
- **Deterministic.** `enter` and `update` come back in next-iteration order; `exit` in prev-iteration order. NaN canonicalises to a single hash + equality class.
- **Each prev row matches at most one next row.** Duplicate next keys: the first occurrence pairs with the matching prev row; later duplicates fall to `enter` (D3-style "keys should be unique"; degrade gracefully).
- **Positional fast path** (`diff_positional`) is used when no user key column is supplied — matches rows by position.
- **Opt-in.** `Plot::track_identity(true)` turns the per-draw rebuild on; it's off by default because nothing in the draw path consumes the triples yet (geoms snap to the current state) and building them costs a hash index plus a key-column snapshot per geom per frame. Animation will interpolate along the `update` edges.

## Why two "composition" modules

There's `crate::composition` (low-level layout engine — anatomy slots, hoist, `TrackOf` chrome mirroring) and `crate::plot::composition::PlotComposition` (high-level lifecycle orchestrator — scale registry, plot map, render driver). They are not duplicates:

- `crate::composition::Composition` is library-agnostic. You could use it for non-plot composition with no scales involved.
- `crate::plot::composition::PlotComposition` *owns* a `Composition` template, captured at construction. On every render it rebuilds the composition fresh from the template, wires in each plot's chrome (`plot.wire(patch, registry, dpi)`), solves, and draws. It also owns the scale registry and the plot-by-name map.

## Composition-level chrome

Chrome belongs to whichever thing owns the space it sits in: a patch's title goes on `Plot`, a title spanning a whole facet grid goes on `PlotComposition`. Nothing is collected or inferred across plots — a legend serving every facet is one legend attached to the composition, not a merge of the per-plot ones.

- **Storage is keyed by composition id.** `PlotComposition` holds `HashMap<String, CompositionChrome>`; the root's entry is keyed on `root_id`, which is the caller's `Composition::id` when they set one and `ROOT_COMPOSITION_ID` otherwise. The id matters because composition chrome rects resolve as `(composition_id, region)` in `CompositionLayout::get` — `BuildState::register_region` only records a region when the composition is named.
- **The unprefixed public methods target the root; the `_at` / `_for` variants address any named composition.** `title` / `subtitle` / `caption` / `set_title` / `clear_title` / `axis_title` / `set_axis_title` / `axis_title_of` / `add_legend` / `add_legend_separate` / `legends` / `clear_legends`, plus `shape_registry` for the registry backing composition legend key glyphs. Each has an id-targeted twin — `title_at` / `set_title_at` / `axis_title_at` / `set_axis_title_at` / `axis_title_for` / `add_legend_at` / `add_legend_separate_at` / `try_add_legend_at` / `legends_at` / `clear_legends_at` — that wires chrome into a nested named composition, which is wired and drawn by the same path as the root's. An id no named composition carries draws nothing; `validate()` reports it as `UnknownChromeComposition`. `theme_override_at` / `set_theme_override_at` merge a `ThemePart` over the composition theme for one composition's chrome — measured *and* drawn against the merged theme, so a band always fits its content. The override applies to that composition's chrome only; it does not cascade to nested compositions or to the plots inside the facets. `background` / `background_at` (+ `clear_` twins) opt a composition into painting its own `Slot::Background` band from the theme's `background` — opt-in because the element is `Set` by default and every nesting level painting unprompted would stack backgrounds. Composition backgrounds are render phase 0, outer-first (depth-first template walk), so a nested grid's band lands over the root's but under every patch, geom, and label.
- **Wiring mirrors the per-plot path exactly.** `CompositionChrome::wire` drops cells into `Composition::slot` / `place_at` using the same helpers `Plot::wire` uses (`title_band_placement`, `text_cell_for_element`, `axis_title_cell`, `legend_stack_measure`), so `theme.text_align_to` and every theme text field behave identically at both levels.
- **Composition chrome draws after the per-plot chrome** (render phase 4). It shares canonical rows with the border facets' own chrome — see `build_wrapped_composition` — so the composition's wider rect paints over the band the narrower per-facet chrome sits in. Both go down before the geoms; see the draw-order convention below.
- **Two things a composition can't have.** `LegendSide::InPanel` panics: an in-panel legend anchors to a panel rect, and the composition's panel cell is filled by its facets. And `TitleLocation::Inside` is ignored for composition axis titles for the same reason — they always take the outer slot.
- **Chrome `Cell`s set on the composition before construction are dropped**, exactly as pre-attached patch chrome is. A raw `Cell` reserves space but carries nothing the orchestrator could draw, so keeping it would produce reserved-but-blank bands. `examples/nesting_faceted_title.rs` shows the low-level path, where the caller solves and draws the cells themselves.

## Error policy

Construction that can only fail through a mistake in the calling code panics, and every one of those carries a `# Panics` section. Where the input plausibly comes from configuration or data rather than a literal, there's a `try_` twin that returns instead:

| panicking | fallible | fails when |
|---|---|---|
| `Plot::new` | `Plot::try_new` | no patch with that id |
| `Plot::add_axis` | `Plot::try_add_axis` | placement doesn't match the projection |
| `PlotComposition::add_legend` | `PlotComposition::try_add_legend` | `LegendSide::InPanel` on a composition |
| `Scale::domain_continuous` | `Scale::try_domain_continuous` | endpoint has no numeric projection |
| `Composition::solve` | `Composition::try_solve` | any `CompositionError` |

`PlotError` is the shared error type for the plot layer. Geom `build_from` validation stays panic-only: a wrong column variant or a channel name the geom doesn't declare is a programming error the runtime geom should never have to handle.

## Conventions

- **Chrome layers against the data by what it is, in three groups.** `PlotComposition::render` runs seven passes, each across every attached plot before the next begins, so one plot's background can never overpaint another's spilled geoms:

  | | pass | contents |
  |---|---|---|
  | under, always | 1–2 | patch background; panel background + grid |
  | frame | 3 *or* 5 | panel outline, axes, facet strips — pass 3 when the plot doesn't clip, pass 5 when it does |
  | geoms | 4 | |
  | over, always | 6–7 | legends (side and in-panel), title / subtitle / caption, axis titles; then the composition's own chrome |

  - **The frame follows `Plot::is_clipped` because the panel outline is the very line a clipped mark is cut against.** Clipped, a mark on the boundary ends in a straight cut flush with the outline; drawn under it, that cut edge lies half across the outline and the border reads as chewed. Stroking the outline last fixes it. Unclipped, the opposite: a mark is *meant* to cross the boundary, and an outline over it would slice it and make it look clipped after all. Axes and strips ride along with the outline they border.
  - **Legends and titles are always over.** A label exists to be read, and an in-panel legend carries an opaque background precisely so it can sit on the data. Composition chrome is entirely labels, and draws after the per-plot ones so a shared title paints over the canonical band it shares with the border facets'.
  - **One thing doesn't fit the split: a polar axis title.** Placing it needs the label extents the polar axis pass measures, so `chrome::polar` draws it inline and it lands in the frame rather than with the other titles. It sits out past the label rail, beyond anything a clipped geom can reach, so the layer it takes never shows.
  - **`Plot::draw_frame_into` and `draw_labels_into`** are the two halves the orchestrator phases apart. `Plot::draw_into` runs a whole plot's passes in the right order and is what a stand-alone (non-orchestrator) caller wants.
- **Channel resolution flows through name binding.** A geom doesn't store its scales directly — it declares channel names and asks `GeomContext` (which carries a `ScaleResolver`) to resolve each name to a `Scale` at draw time. In production the resolver is the orchestrator's binding map + registry; in tests it's a hand-built `DirectScaleResolver`.
- **Two plots sharing a scale name share the same `Scale`.** This is by design and is the only way to share axis configuration across plots.
- **`Raw(...)` bypasses scales.** Wrapping a channel value in `Raw(...)` produces `Channel::RawConstant` / `Channel::RawData`, which the per-row resolver passes through untouched. Used when a value is already in the geom's output space (panel fraction, `Color`, pt size).
- **Temporal values project to f64 before entering a continuous scale.** Dates → days, DateTimes → microseconds, etc. Tick labels reverse the projection.
- **Chrome text is measured at the width it will be drawn at.** A measure that lays its run out unconstrained while the draw pass wraps reserves one line for an N-line block, and the surplus lines get clipped. Text that wraps at draw time either goes through `Cell::measured(run)` (the solver re-breaks via `Measure::height_at`) or re-breaks inside its own `Measure` at the same width, minus the same padding and text margin, that the draw pass uses — `chrome::strip::StripMeasure` is the worked example, including `WidthHint::NeedsHeight` for the rotated case where the thickness depends on the strip's length. Text that draws on one line (tick labels, rotated axis titles) anchors on the run's natural width, never on `Measure::width_hint` — the hint is the longest unbreakable cluster, a wrap lower bound that undershoots any label containing a space.
- **Unwrapped chrome shapes through `chrome::text::ChromeRun`.** Break labels, legend and colorbar titles, polar labels and legend text swatches all shape at natural width and never re-break. `ChromeRun` is the one type both the measure and the draw pass hold, so a slot can't reserve a box shaped one way and paint one shaped the other — the failure mode that made the two drift when each site built its own `TextRun`. A slot opts into markdown by carrying a `RichChrome` (built once per slot by `rich_chrome_for`, so every label it shapes shares one sheet `Arc`); `None` shapes plain text and keeps the separate outline pass.
  - **The shaped-run cache is thread-local.** Every public chrome entry point (`axis::measure`, `legend_measure`, `render_legend_stack`, …) is API a host calls, so threading a cache reference through them would break those signatures. `RichKey` already covers everything that decides what a run looks like, so one cache per thread only lets plots dedupe labels they share. Rendering is single-threaded by design, which is what keeps `Rc` sound.
- **The theme's root `text` element reaches every text slot, legends included.** `Theme::resolved_axis` folds it in through `PerAxis::resolve_with_root`; `chrome::legend::legend_text_elements` takes it explicitly and `AxisTheme::resolved_with_root` carries it into a legend's break-label cascade. A figure-wide font, colour or `markdown` switch set once on `theme.text` is expected to land on a legend title the same way it lands on an axis title.
- **Rotated text wraps against the edge it runs along.** `plot::rotated_wrap_width` projects the target rect onto the text's advance direction, so a quarter-turned block breaks at the rect's height rather than its (narrow) screen width.
- **Legend collapse runs per render, not on attach.** `add_legend` / `add_legend_separate` (on both `Plot` and `PlotComposition`) only store the legend and hand back an id; `chrome::legend::collapse_legends` folds compatible legends together inside `wire` and `draw_labels_into`, which must call it with the same registry + locale so measured space matches what's drawn. Compatibility compares the *scales* the two legends resolve to (`Scale::legend_equivalent_to`: same family, transform, domain, breaks and labels) rather than the scale names, so two separately configured scales trained to the same values share one legend. Colorbars collapse under a stricter condition: since the surviving bar has to stand in for both, the bodies must agree on step mode, sample count and every aesthetic binding, and the scales behind those bindings must be `Scale::visual_equivalent_to` (legend-equivalent *plus* the same output range). `add_legend_separate` sets `Legend::merge = false` to opt a legend out of being folded into an earlier one.

## Cross-references

- `composition/` — the layout engine; `PlotComposition` owns one.
- `scene/` — `Plot`'s draw passes issue calls against a `&mut dyn SceneBuilder`.
- `primitives/` — geoms construct paths via `primitives` before drawing.
- `shape.rs` — `Plot` carries a `ShapeRegistry` for marker / endpoint glyphs.
- `text/` (gated) — chrome rendering depends on `TextRun`.
