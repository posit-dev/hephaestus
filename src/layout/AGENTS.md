# src/layout/AGENTS.md

Grid-only, zero-dependency layout solver. Compose n×m grids recursively, solve to a flat `HashMap<CellId, Rect>`.

## What this module does

The public API covers: n × m grids, content leaves with an intrinsic-size protocol, recursive nesting with row / column placement and spans, per-edge insets in physical or relative units, the `respect` flag (from R grid's `grid.layout(respect = TRUE)`) for cross-axis fr coupling, opt-in iteration for content whose width depends on its height, `Extent::TrackOf` cross-grid references (used by `composition/` to mirror chrome tracks across nested compositions), and `Grid::natural_size` — the grid's intrinsic minimum size (`Fixed` absolute with percent floored at zero, `Auto` at content including spanning-child deficit distribution, `Fr` at `Σf × max(minᵢ/fᵢ)` so rendering there squeezes no track below its minimum), the same two-pass `Measure` walk the solver runs, exposed for hosts that size their canvas to the content.

Layout is unconditional — built into every cargo profile, no feature flag.

Files: `mod.rs` (the grid vocabulary — `Grid`, `Track`, `Placement`, `Inset`, `Layout`), `length.rs` (`Extent` and its arithmetic), `measure.rs` (the `Measure` / `WidthHint` leaf protocol and `Cell`), `solver.rs` (the two-pass solver), `tests.rs`.

## Core types

- **`Grid`** — n × m grid. Built with `Grid::new(widths, heights)`. Place children with `Grid::place(row, col, span_rows, span_cols, child)` where the child is `impl Into<Node>` (either a `Cell` or another `Grid`). `Grid::cell()` is shorthand for `Cell::empty()`. `Grid::respect()` enables cross-axis fr coupling.
- **`Track`** — per-row / per-column sizing. `Track::Fr(f64)` (fraction unit), `Track::Auto` (size to content), or `Track::Fixed(Extent)`.
- **`Extent`** — `Sum { px, inches, percent }` (the common linear combination), plus `Min(Box, Box)` / `Max(Box, Box)` for deferred pointwise resolution, plus `TrackOf { grid, axis, track, span }` for cross-grid references that resolve at solve time.
- **`Inset`** — per-edge inset within a cell (left / right / top / bottom). Reference frame: the parent grid cell area (the union of tracks the child spans). "1 cm left + 25% right" means "1 cm from the cell's left, 75% of the cell width."
- **`Cell`** — a leaf. `Cell::empty()` is a zero-measure leaf; `Cell::measured(impl Measure + 'static)` carries arbitrary content (text shaper, chart, image).
- **`Node`** — internal enum: either a `GridNode` or a `Cell`. `Grid::place` accepts `impl Into<Node>` so callers pass either kind transparently.
- **`Placement`** — `Placement::at(row, col).span(rs, cs)`. 1-indexed; placements outside the grid clamp to a zero-area rect rather than panicking.
- **`Measure` trait** — leaf protocol: `width_hint(dpi) -> WidthHint`, `height_at(width, dpi) -> f64`, optional `width_at(height, dpi) -> f64` for iteration.
- **`WidthHint`** — `Min { seed }` or `NeedsHeight { seed }`. The latter opts the cell into the iteration loop.
- **`Layout`** — solve result: `HashMap<CellId, Rect>` plus per-grid track metadata.
- **`CellId`** — opaque id assigned to every tagged grid / cell, used as the layout key.
- **`Axis`** — `Width` / `Height`. Selects which axis of a target grid a `Extent::TrackOf` references.

## Solver — width-major two-pass

1. **Pass 1** walks the tree resolving every column track. Auto columns use child `min_width` recursively, with `WidthHint::Min` / the current seed for leaves. Records per-grid `(col_sizes, x_range)` in side tables indexed by the node's dense index, assigned to every grid and cell by the pre-pass walk.
2. **Pass 2** walks the tree again with all widths known, resolving rows. Auto rows query each child with `height_at(child_width)`.
3. After the two passes, a separate `emit_rects` walk produces the flat `HashMap<CellId, Rect>`.

Both passes are the *same code*. Track resolution, Auto sizing, placement and inset arithmetic are written once against the `AxisView` trait and instantiated for `Horizontal` (columns) and `Vertical` (rows); the `MinSizer` trait supplies the two steps that genuinely differ per pass — how a leaf reports its size (`width_hint` versus `height_at`), and what cross-axis size a child was allotted (unknown in pass 1, resolved in pass 2).

`Track::Auto` resolves in pass 1 for cols (from `min_width` queries: cells use `WidthHint::Min { seed }`; grids recurse) and in pass 2 for rows (from `height_at(known_width)` queries). A child occupying a single track on the sized axis sizes that track directly. A child spanning several tracks distributes its **deficit** — its content size minus the spanned tracks' current sizes and interior gaps — equally across the spanned `Auto` tracks, processed in ascending span order (the same grouping CSS grid applies), **unless its span contains an `Fr` track**: `Fr` is the designated slack absorber, so such a child fits without distorting intrinsic tracks. The rule in one sentence: a grid axis without `Fr` is content-sized, by every child. At render time an `Fr`-crossing child contributes nothing, but `natural_size` cannot drop it — the floor must fit it — so `NaturalWalk` additionally raises the per-fr share until the spanned tracks cover the child (its deficit over the Auto/Fixed tracks it crosses lands on the `Fr` minimums, max-combined in ascending span order). That is what lets content that legitimately overlaps `Fr` tracks — a table body spanning the chrome rows around the panel — report a truthful minimum. `MinWalk` (solve) keeps the exclusion, and both walks share one distribution helper for the Auto case so a grid renders at its natural size without squeezing anything. Regression tests: `natural_size_span_crossing_fr_raises_the_share`, `natural_size_fr_spans_combine_in_ascending_order`. Spanning the **cross** axis is fine in pass 2 — widths are known by then, so a child spanning several columns contributes to its Auto row(s) using `height_at(sum_of_spanned_widths)`. Pass 1 has no counterpart because row heights aren't resolved yet. Regression tests: `multi_span_contributes_to_auto_row_in_pass_2`, `auto_multi_span_distributes_the_deficit`, `auto_multi_span_with_fr_in_span_is_skipped`.

`Grid::natural_size` resolves `Extent::TrackOf` sizers iteratively too: each round reads the previous round's natural track sizes of the grid a reference names (starting from zero), so chrome mirrored across nested grids counts at its real size. Every quantity only grows as references do, so the loop climbs to a fixed point and stops once the tracks settle, capped at `NATURAL_MAX_ITER` rounds (a level of nesting costs one round to propagate; a reference cycle that grows without bound hits the cap).

The recursive intrinsic-size query is memoized per node for the duration of a pass — its inputs (seeds, or pass 1's widths) are fixed within one iteration, and every ancestor with an Auto track would otherwise re-walk the whole subtree.

`respect()` implements a variant of R grid's `allocateRespected`: per-fr-w and per-fr-h are clamped to the smaller, with each axis's per-fr divided into `total_fr = respected + unrespected` (rather than just the respected portion) so unrespected sibling tracks retain their share before the aspect lock claims the rest of the axis. A 2×2 grid with one square-locked cell and three flex cells therefore resolves cleanly — the locked cell gets the min-axis fr share, the flex siblings absorb the leftover on each axis. Width-pass needs height-axis numbers it doesn't have yet, so it works from *provisional* row heights: Auto rows count as 0 on iteration 0 (a safe lower bound — they only grow from content) and reuse the previous iteration's resolved heights from then on. Pass 2 re-clamps using the actual per-fr-h. With no Auto rows the provisional matches the actual exactly.

Those provisional heights feed **two** consumers, and both must use the same numbers — they come from one provisional resolve of the row axis: its free space sets the cross-axis scale the column respect clamp uses, and its track sizes set the y-window handed to each child. A child spanning Auto rows whose window omits their height reads the height axis as tighter than it is — for a respected child that undersizes its aspect-locked cells and leaves the surplus as centering slack, which surfaces as dead space between siblings rather than at the composition's outer edge. Regression test: `nested_respected_grid_sees_full_window_height`. With Auto rows that grow from content, the grid is allowed to **exceed** respect's prediction in height — content height wins; respect becomes a best-effort coupling, not an inviolable invariant.

## Iteration

Iteration kicks in when any cell returns `WidthHint::NeedsHeight { seed }` **or** when any `Extent::TrackOf` reference appears in the tree.

The solver loops the width + height passes up to `MAX_ITER = 5` times. Between iterations it queries each iterative cell's `width_at(resolved_height)` and damps with factor `DAMPING = 0.5` (`new = 0.5·proposed + 0.5·prev`) to kill the rotated-wrap 2-cycle. Convergence (`|new - old| < EPSILON = 0.5 px` per path) breaks the loop early.

`Extent::TrackOf` references resolve to 0 on iteration 0; on later iterations they pick up the resolved track size from the previous iteration. Forward references converge in 1–2 iterations; cycles will not converge and exhaust `MAX_ITER`.

The cap is a **safety valve, not a correctness guarantee** — rotated wrapped text genuinely oscillates and the solver accepts the last damped state. Iteration scope is the whole tree (re-solve from root); parent-scoped iteration is a follow-up if needed.

## Conventions

- **`Extent` is the layout measurement; `agalma::style::Length` is the typographic one.** They are different vocabularies — `Extent` resolves to pixels against a dpi and can reference another grid's track; `Length` is a pt value that may be relative to a parent font size. The names are distinct so `hephaestus::Length` can mean the one users write in themes.
- **`Extent`, `Track`, `Inset` are `Clone` but not `Copy`** because of the `Box`es in `Min`/`Max`. The solver pattern-matches by reference and uses `Option::as_ref()` on `Inset` fields.
- **Constructors `px` / `mm` / `cm` / `inch` / `pt` / `percent`** produce a `Sum`. `Extent::min` / `Extent::max` produce `Min` / `Max`. `Extent::track_of` / `Extent::tracks_of` produce `TrackOf`.
- **Arithmetic** (`+`, `-`, unary `-`, `*f64`, `/f64`) reduces field-wise on `Sum + Sum`; addition **distributes** through `Min` / `Max` exactly (`min(a, b) + c = min(a+c, b+c)`); negation and negative-scalar multiplication flip `Min` ↔ `Max`. `TrackOf` is opaque to arithmetic — it composes with `Min` / `Max` transparently but `+ / - / *` on a tree containing `TrackOf` panics. Use `tracks_of(..., span)` to express a multi-track sum.
- **Resolution helpers** — `length_to_px(&Extent, dpi, axis)` walks the tree; `length_to_px_abs(&Extent, dpi)` treats the percent term as 0 (used for intrinsic-min computation).
- **1-indexed placements clamp on out-of-range.** A row 99 in a 5-row grid resolves to a zero-area rect, not a panic.
- **No external dependencies.** Cross-axis `respect`, the iteration loop, and `TrackOf` references don't fit CSS Grid's independent-axis fr distribution; once fr resolution is hand-rolled, the rest is small enough that adding a dep costs more than it saves. **Don't add taffy or another layout engine.**
- **Grid-only public API.** Don't add flex / flow / float concepts — same intersection-rule discipline that governs the scene API. If a layout shape doesn't fit a grid, it probably belongs in `composition/` (which composes grids) rather than as a new primitive here.

## Cross-references

- `composition/` — builds on top of `layout`. The patchwork chrome-mirroring mechanism is exactly `Extent::TrackOf` references between nested `Grid`s.
- `text/` — `TextRun` implements `Measure`, so a shaped string drops into a `Cell::measured` and participates in Auto sizing and iteration.
