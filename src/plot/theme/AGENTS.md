# src/plot/theme/AGENTS.md

The theming system for the high-level plot API. Defines visuals for every chrome surface (plot / panel / axes / legends / strips) and every geom's per-channel defaults, all resolved through one cascade with one set of concrete fallbacks.

## What this module does

A **theme** is the visual specification a `PlotComposition` applies to every attached plot at render. It bundles:

- a semantic colour palette (paper / ink / accent),
- root text / line / rect styling that every typed sub-element cascades from,
- chrome slots (titles, backgrounds, grid lines, axes, legends, strips),
- per-geom default styles, and
- a `Locale` threaded into tick formatting.

The orchestrator owns one `Arc<Theme>` (`SharedTheme`) and applies it to every plot. Each `Plot` may carry an optional sparse `ThemePart` override, merged on top of the composition theme at render time so per-plot tweaks don't fork the whole theme tree.

## Layered design

The theme system has **four mechanically independent layers** that combine at resolve time:

1. **Semantic palette** — `Palette { paper, ink, accent, named }`. Every chrome colour is a [`ThemeColor`] reference into the palette (a `Mix` / `Alpha` of palette anchors, or a `Named` entry of `Palette::named`), so `Theme::invert()` swaps paper ↔ ink to flip a light theme into a dark one in one line.
2. **Reusable element types** — `TextElement` / `LineElement` / `RectElement`. Each field is `Option<T>` and cascades per-field through the parent chain; after cascading, any remaining `None` falls through to the per-type `*_concrete_defaults()` safety net.
3. **`Element<T>` wrapper** — every chrome slot is `Element::Inherit` (walk up), `Element::Blank` (skip the draw call), or `Element::Set(T)` (override). `Blank` short-circuits to `None`; it never falls through.
4. **Cascade containers** — `PerChannel<T>` (per-projection-channel) and `Sided<T>` (per-(channel, side)) for chrome that varies by axis / facet side, `Alternating<T>` (`all` → `odd` / `even` parity layers) for striped table rows and columns, plus `PerAxis` for the richer per-field axis cascade.

Mixing these — palette references + Option-per-field cascade + Inherit/Blank/Set + per-side containers — is what lets one `Theme` express both "thicker tick marks everywhere" and "hide just the bottom-axis title" without per-slot copy-paste.

## Module map

- **`palette.rs`** — re-exports `Palette` (paper / ink / accent anchors plus the `named` free-form color map), its sparse override `PalettePart` (per-anchor `Option`s; named entries merge per entry, a `None` definition removes), and `ThemeColor` (`Fixed` / `Paper` / `Ink` / `Accent` / `Mix` / `Alpha` / `Named`) from [`crate::style_vocab`].
- **`length.rs`** — re-exports `Length::Abs(pt)` / `Length::Rel(multiplier)`, the `Margin` 4-sided container, and `MarginPart`, its sparse per-side override, from [`crate::style_vocab`]. `Length::resolve(parent_pt)` is one step; walking the inheritance chain is the caller's job. These types live at the crate root so the text layer can resolve them without depending on `plot/`.
- **`element.rs`** — `Element<T>` (the Inherit / Blank / Set wrapper), the three element types (`TextElement` / `LineElement` / `RectElement`), the `*_concrete_defaults()` safety-net constructors, and the alignment / rotation enums (`HAlign`, `VAlign`, `AlignTo`, `Rotation`). `RectElement`'s border is per-side in width, color, dash and style (`border_widths_pt` / `border_colors` / `border_linetypes` / `border_styles`, each a `[Option<…>; 4]` in `[top, right, bottom, left]` order); a `None` side falls back to the scalar field, and a layer that sets its own scalar re-anchors its unset sides to that scalar rather than inheriting the parent's per-side values. `LineElement` and `RectElement` both carry the `style` — `LineStyle::Single` (default) or `Double`, two parallel strokes at the CSS ⅓/⅓/⅓ decomposition — and every consumer honors it: straight segments offset along the normal, rect outlines stroke an inset and an outset rect (corners miter per sub-stroke), curved paths (polar grid circles, the circular panel outline, graticules) stroke twice scaled about the bounding-box center, exact for circles.
- **`font.rs`** — `FontSpec` (sparse modern font surface: family / weight / width / style / features / variations) with per-field cascade and per-tag list merge.
- **`cascade.rs`** — `PerChannel<T>` and `Sided<T>` — the wholesale-cascade containers used for grid lines and strips — plus `Alternating<T>`, the parity container (`all` → `odd` / `even`) used for table body rows.
- **`table.rs`** — `TableTheme`: the table's structural cascade, mirrored by a sparse `TableThemePart` applied field-by-field through `ThemePart::table` — the same override shape as `PlotThemePart`. Sparse `TableCellTheme` roles layer heading rows (`spanner` / `column_label` / `stub_head`) over `heading.all`, body rows through `Alternating`, and stub cells above their row's parity. Rules are region boxes: `TableRules` holds one `RegionRules { horizontal, vertical, frame }` per region — `header` (title/subtitle), `labels` (spanners, column labels, stub head), `stub`, `body` (data, row groups), `summary`, `grand_summary`, `footer` (footnotes, caption — gt's `<tfoot>`, outside the body box) — plus `all`, the whole-table region whose `frame` is the table box and the root of every cascade. One macro-declared region table in `table.rs` generates the `RuleRegion` enum, the `TableRules` fields, the `region()` accessor and the metadata — cascade parent, tie rank, frame behavior — so those can never drift: `stub` and `summary` cascade through `body` first, and `grand_summary` through `summary` — they are the body's children — so a body frame side (e.g. the table's bottom rule) runs under the stub column and the summary rows without being set there too. The special body regions participate only in rules internal to the full body region: facing any body cell — body, stub, summary or grand summary — their frame claims, so the grand summary's double rule draws against body rows and summary runs alike; facing the edge of the body — the footer, the table's edge — the claim delegates to the body's frame, so the box closes with the body's own border. The summary regions zero their interiors by default (an explicit 0pt `Set`, so the body's hairline can't cascade through), so each frame boxes its contiguous run: no rule between consecutive summary rows, gt's double 6px rule around a grand summary run — and `row_group`, an edge-only region: group membership is structural (a `group` tag on `TableRow`, orthogonal to a row's region, so no cell kind maps to it — its `vertical` and `frame` never claim), and its `horizontal` claims every boundary where two different groups meet (a group against ungrouped rows gets none) — spilling the separator over the stub column with no stub setting to sync — except where a rowspanned cell crosses the boundary: no rule draws through a cell's interior, so an outer group label spanning several inner groups is cut only where it actually ends. Group labels come in two kinds: a full-width `RowGroup` (body's rule region) and a stub-placed `StubRowGroup` (the stub's rule region — the stub's interior verticals pass between it and the neighbouring stub columns), both styled through the same `row_group` theme layer. A group label's own border claims run from its left edge to the gridded right edge — the reach of the band it governs — so a nested label styles the band's whole edge without reaching left into outer labels that continue. Claims derive from cell adjacency per edge segment (never block contiguity): same region → interior rule; boundary → the facing frame sides compete, wider wins, ties cell border > `row_group` > `labels` > `header` > `stub` > `body` > `grand_summary` > `summary` > `footer` > `all` — the region table's one rank, which frame paint order also derives from. Intersections follow CSS border-collapse precedence: the wider border wins the crossing, a double border beats a solid one at the same width, and the loser is clipped at the winner's band rather than painting through it. Padding follows gt's per-slot model: `TableCellTheme.padding` overrides `cell_padding` per side per role layer (the heading block pads tighter than the body by default), and the four free-text slots, which are not cell themes, take `title_padding` / `subtitle_padding` / `caption_padding` / `footnote_padding`. `resolve*` methods take the effective `&Theme` and return concrete bundles so the table renderer holds no theme-walking code — and every cascade terminates at a root element: cell text through `theme.text`, interior rules through `theme.line`, cell backgrounds and rule frames through `theme.rect` (frame stroke fields fall further to `theme.line`), then the concrete defaults. The four free-text slots additionally cascade through the shared `title` / `subtitle` / `caption` elements before the root text, so a table's headings read exactly like their plot counterparts unless the table theme says otherwise (`TableTheme::default()` leaves them `Inherit`; `gt()` pins its own look). `spanner_gap` insets a spanner's background fill and border claims horizontally by half the gap per side, so adjacent spanners' fills and rules never touch; cell text and region inference extents keep the full track rects.
- **`axis.rs`** — `AxisTheme`, `PerAxis` (three-layer per-field cascade), `ResolvedAxis` (the bundle returned by `PerAxis::resolve`), and `axis_concrete_defaults()`.
- **`legend.rs`** — `LegendTheme` with `KeyTheme` / `BarTheme` sub-structs and `Direction` (`Auto` / `Horizontal` / `Vertical`).
- **`geom.rs`** — `GeomTheme` and the per-geom default sub-structs (`PointDefaults`, `LineDefaults`, `ShapeDefaults`, `TextDefaults`, `TextFitDefaults`, `ImageDefaults`).
- **`theme.rs`** — the top-level `Theme` struct, its sparse `ThemePart` mirror, and `SharedTheme = Arc<Theme>`. `Theme` holds the general slots every patch shares — palette, root elements, `title` / `subtitle` / `caption` + `text_align_to`, `background`, `margin`, `padding`, `locale` — plus the two sub-themes `plot` and `table`. The root `text` and `line` are fully populated; the root `rect` is deliberately border- and fill-inert (no fill, no border color or width), because a border exists only where an element sets both its color and its width — cascading the root rect supplies dash / style / corner radius but can never conjure a border or a fill on an element that set neither. `Theme::rich_text` holds the `Arc<RichTextStyleSheet>` every markdown-enabled text slot resolves selectors through; `ThemePart::rich_text` overrides it per plot.
- **`plot.rs`** — `PlotTheme`, the plot-specific sub-theme (panel chrome, grids, axes, legends + `legend_variants`, strips, `GeomTheme` defaults) and its sparse `PlotThemePart` mirror, applied field-by-field through `ThemePart::plot`. `PlotTheme::default()` carries the `theme_gray` panel look the built-in variants override.
- **`builtin.rs`** — pre-built variants: `Theme::default()` / `dark()` / `minimal()` / `classic()` / `bw()` / `void()`.
- **`yaml/`** — the hand-authorable YAML theme loader and exporter (`theme-yaml` feature; format spec in `docs/theme-yaml.md`). `serde_yaml` parses; the color / length / margin / linetype micro-grammars are hand-written in `yaml/scalar.rs`. Loading resolves the `extends` chain first, then bakes the cascade onto the working theme per slot — so wholesale internal fields (`legend`, `geom`, `heading`) still honor omission-means-inherit, and palette overrides substitute self-references against the base definition before inserting. Subtree `blank` expands to the most-specific cascade layers only, because the internal per-field cascade lets a parent-layer `Blank` veto a deeper `Set` (the exemption form would silently fail otherwise). The exporter (`yaml/export.rs`: `export_theme` full, `export_theme_diff` sparse-over-`extends`) emits canonical key order against the same base the loader merges over; a slot `Inherit` where the base sets the slot spells `inherit` (the loader reads it back as `Element::Inherit`), and a *cleared field* inside a `Set` spells `null` (`none` on a color) — the parser records it as a reset applied after the per-field cascade, which reads `None` as "no opinion" and would otherwise fall through to the base's value. A document may declare `complete: true`: it then merges over `Theme::null()` — the empty theme (all slots `Inherit`, root fields unset, spacings zeroed, grayscale palette with no named colors) — instead of `Theme::default()`, so nothing from a built-in variant creeps in and omission genuinely means no opinion (slots cascade to the file's roots; unset numerics read the format constants). It is mutually exclusive with `extends`; an `export_theme` document spells every field explicitly — including `null` for unset geom / legend numerics — and round-trips over the null base unchanged. Every built-in variant round-trips exactly, `classic()`'s unpinned table colors and `void()`'s cleared axis fields included; the merge-not-replace exceptions (border arrays, feature / variation lists, rich-text selector fields) are listed in the spec. The serialized default theme in the spec is pinned by `tests/fixtures/theme_default.yaml`, which must load to exactly `Theme::default()` — keep the doc, the fixture and `builtin.rs` in step.

## The cascade — how a field resolves

For a chrome field at draw time, the resolver walks **most-specific → least-specific** and stops at the first concrete value, per-field:

1. **Per-plot override** — `Plot::theme_override(ThemePart)` merged on top of the composition theme by `Theme::merge`.
2. **Most-specific container slot** — for axes: `by_channel_side[ch][side]` → `by_channel[ch]` → `all`. For grids: `by_channel[ch]` → `all`. For strips: `by_channel_side[ch][side]` → `by_channel[ch]` → `all`.
3. **`Element<T>` semantics** — `Set(v)` wins; `Blank` short-circuits to `None` (the chrome renderer skips the draw call); `Inherit` skips that layer and continues.
4. **Per-field merge** — within an `Element::Set(T)`, each field of `T` is `Option<...>` and cascades independently against the parent layer's resolved `T`.
5. **Root element** — chrome that has a sibling root (axis title / axis text cascade through `theme.plot.axis.all.text`, every text-shaped slot ultimately through `theme.text`) merges through it before the safety net.
6. **Per-type concrete defaults** — `text_concrete_defaults()` / `line_concrete_defaults()` / `rect_concrete_defaults()` / `axis_concrete_defaults()`. Any `Option` still `None` after the chain picks up its absolute fallback here. These constants are also the bottom-of-cascade *parent* values that `Length::Rel` resolves against (e.g. axis tick label `Rel(0.8)` ultimately reads against `DEFAULT_TEXT_SIZE_PT = 11.0`).

The `cascade_*` helpers in `axis.rs` implement steps 3–5 for the axis layers; `Element::cascade` and the per-element `TElement::cascade(&self, parent)` methods do the per-field work elsewhere.

**`Blank` is not `None`.** `Element::Blank` means "the user said hide this"; it does not walk further up. `Element::Inherit` means "no opinion at this layer"; it falls through.

## Length, `rel()` and root anchors

Every numeric measurement that benefits from inheritance is a `Length`:

- `Length::Abs(pt)` — absolute pt value. Parent ignored.
- `Length::Rel(m)` — multiplier against the parent's already-resolved pt value. `Rel(1.5)` = 1.5× the parent.
- `Length::Anchored(anchor, m)` — multiplier against a root element's resolved value (`LengthAnchor::TextSize` / `TextLineheight` / `LineWidth`), read from the `LengthAnchors` in scope rather than from the parent. This is the theme-level counterpart of CSS `rem`: a fixed, nameable reference frame that does not depend on which slot consumes the length. `LengthAnchors::from_theme(theme)` derives the context from a theme's root elements (the way chrome draws them); `LengthAnchors::DEFAULT` is the bottom-of-cascade fallback for contexts with no theme — and for anchors referenced inside their own root element, so an anchor never depends on itself. Anchored lengths are symbolic, so an `extends` child or per-plot override that changes a root element re-anchors every referenced length.

Resolution is one hop: `length.resolve(parent_pt, anchors)`. The caller is responsible for assembling the parent chain and, where a theme is in scope, the anchors. The `DEFAULT_*_PT` constants (living in `style_vocab.rs`, re-exported from each submodule: `DEFAULT_TEXT_SIZE_PT`, `DEFAULT_LINEWIDTH_PT`, `DEFAULT_TICK_LENGTH_PT`, etc.) are the bottom-of-chain parent values — chrome sites that need to resolve a `Rel(_)` without a deeper parent use those constants directly.

`Length::default() = Rel(1.0)` — "same as the parent". A safe default for sub-element fields that should inherit unless explicitly overridden.

## Palette mechanics

Three semantic anchors:

- `paper` — background (panel + plot backgrounds, light grids in light themes).
- `ink` — foreground (text, axis lines, panel borders, default stroke for geoms).
- `accent` — highlight (default fill for geoms with no fill scale; legend / strip accents).

`ThemeColor::Mix(a, b, t, space)` and `ThemeColor::Alpha(inner, a)` build derived shades. Defaults use mixes of paper/ink to reproduce ggplot2's grey anchors — `ThemeColor::mix(Paper, Ink, 0.08)` resolves to grey92 against the default white-paper / black-ink palette, and to the symmetric dark shade after `invert()`. That's the whole reason chrome doesn't hardcode RGB constants: a single `invert()` should round-trip cleanly.

**Shared shades are named, not restated.** `Palette::named` is a free-form string → `ThemeColor` map (definitions may reference the anchors, mixes and other named colors), and elements address an entry as `ThemeColor::Named(name)`, resolved at draw time against the effective palette. The default palette registers the `theme_gray` ramp as names — `panel` (grey92), `strip` (grey85), `strip_text` (grey10), `tick` (grey20), `tick_text` (grey30), `grid` (paper) — and every default-theme consumer references the name: panel fill, legend key swatch and table body all read `panel`, so one `Palette::set_named` re-levels them together. The one lighter shade — the table's summary fill, grey96 — is not a ramp entry but a derivation, `mix(named("panel"), Paper, 0.5)`, so re-leveling `panel` moves it with the body it lightens. This is also how `Theme::dark()` works: it restates four levels of the ramp (`panel` grey50, `grid` grey42, `strip`, `strip_text`) rather than overriding elements, which is what ggplot2's `theme_dark` is — `theme_grey` with different levels. An unknown name or a reference cycle resolves to `ink`; the resolution depth cap lives in `style_vocab.rs`. Users may register their own names (a brand's "highlight", say) and reference them from any element. `bw()` references the same names from the other side — its grid is `panel`, its borders `tick`.

**Mixes are sRGB, unlike colour scales.** `ThemeColor::mix` builds its `Mix` with `ColorSpace::Srgb` — `t` is a channel fraction between the two anchors, which is what makes the grey anchors land on their nominal levels and what keeps `invert()` symmetric. `ColorSpace::Oklab`, the crate-wide default for data-driven colour, would move grey92 off 0.92. `ThemeColor::mix_in(a, b, t, space)` opts a single mix into another space, for a perceptually even blend between two saturated anchors.

Use `ThemeColor::Fixed(Color::rgb(...))` only for things that must lock to a specific colour regardless of palette (a red error annotation, etc.).

## Axis cascade specifics

`AxisTheme` carries seven slot fields plus six typed `Option<Length>` / `Option<TitleLocation>` fields. The axis-specific cascade in `PerAxis::resolve(ch, side)` does **per-field merging**, not whole-element override — a user who sets `by_channel_side[0][0].tick_length` without touching anything else gets just that one field changed, with every other field walking up through `by_channel[0]` → `all` → defaults.

The `ResolvedAxis` returned is a concrete bundle ready to draw. `Length` fields stay unresolved at this stage so the chrome renderer can apply them against the right per-call parent (text size against base text, tick length against the line root).

Legends reuse `AxisTheme` for their tick-labels-and-ticks component (`LegendTheme.axis`); `axis.title` is ignored on legends — the legend's overall title sits on `LegendTheme.title`. This sharing is what lets "thicker tick marks everywhere" propagate to legend bar ticks too.

## Rotation and curved baselines

`Rotation::Along` / `Across` are surface-aware:

- **Straight baselines** (Cartesian axes, colorbar rails) — `Along` rotates the text as a single string parallel to the baseline (0° on Top / Bottom, 90° on Left / Right); `Across` is perpendicular.
- **Curved baselines** (polar angular axes — title and tick labels) — `Along` lays the text out **along the arc** via text-on-path so each glyph sits at its own tangent; `Across` orients each character radially. The chrome renderer picks the text-on-path path when the surface is curved.

`Rotation::Degrees(d)` is unconditional — always a single straight rotation regardless of surface.

## Text outlines

`TextElement::text_stroke` / `text_linewidth_pt` mirror the `text_stroke` / `text_linewidth` channels on `TextGeom` and `TextFitGeom`, so an outlined chrome label and an outlined data label are specified the same way. A resolved outline color emits a stroke-only glyph pass *behind* the fill pass, so the visible band is the outer half of the width. The fill pass owns picking; the outline records `PickId::Skip`.

Three things worth knowing:

- **`text_stroke` is the one field `text_concrete_defaults()` leaves `None`.** A concrete value there would halo every string in the figure. Because `None` is the terminal "fill only" value rather than a hole to fill, chrome reads it directly instead of through the `.expect("… default")` pattern the other fields use — and a child layer cannot *clear* an outline a parent set by writing `None`. Set `text_linewidth_pt: Abs(0.0)` for that; the resolver's positive-width guard turns it into no outline pass.
- **`text_linewidth_pt` resolves against `DEFAULT_LINEWIDTH_PT`, not the text size.** An outline is a linewidth, and every other linewidth in the theme resolves against that constant. With the text size as parent, `Length::default() == Rel(1.0)` would mean a full em of ink instead of one hairline.
- **Outline thickness does not participate in measurement**, matching the text geoms — otherwise every themed halo would shift axis and legend layout. A deliberately heavy outline needs clearance from `margin`, which *is* measured.

`crate::plot::plot::text_outline_from` resolves the pair into a `TextOutline { brush, stroke }`; `draw_text_outline_pass` emits it. Chrome that only receives a resolved brush carries the outline alongside it: `AxisChromeStyle.text_outline` (covering cartesian tick labels, polar radius labels, and both legend tick rails) and `LegendTextPaint.outline`. The polar titles build glyph runs by hand, one per glyph for text-on-path, so they duplicate the run with `style: Some(&stroke)` rather than calling `draw_text_outline`.

## Geom defaults

`GeomTheme` mirrors every geom's old hardcoded `DEFAULT_*` constants. Colour fields are `Option<ThemeColor>` (`None` = channel-or-nothing); the numeric fields (sizes, linewidths, weights, anchors, opacities) are `Option` too, with `None` falling back to the documented format constants at the read site (`DEFAULT_POINT_SIZE_PT`, `DEFAULT_LINEWIDTH_PT`, `DEFAULT_TEXT_GEOM_SIZE_PT`, `DEFAULT_GEOM_ANCHOR`, …, re-exported from `plot::theme`) — the geom counterpart of the element types' `*_concrete_defaults()` net. Legend dimensions follow the same pattern: `KeyTheme.width` / `height` and `BarTheme.length` / `width` are `Option<Length>`, falling back to `DEFAULT_KEY_SIZE` (1.2 × the root text lineheight, expressed as a `Length::Anchored`) / `DEFAULT_BAR_LENGTH` / `DEFAULT_BAR_WIDTH`. `GeomTheme::null()` / `LegendTheme::null()` leave every field unset; `PlotTheme::null()` / `TableTheme::null()` / `Theme::null()` assemble those into the empty theme a `complete: true` YAML document merges over. Geoms read defaults at draw time from `ctx.theme.plot.geom.<geom>.<field>` via the `resolve_color_channel_or_theme` / `resolve_cap_channel` / etc. helpers in `plot/geom/resolve.rs`. The pattern:

- A bound channel wins (channel value resolved through scale).
- No channel bound → theme default applies.
- Theme default is `None` (colours) → the geom emits nothing for that aesthetic (the pre-theme "channel-or-nothing" semantic).

The defaults are intentionally minimal — only style-related values a theme might reasonably override. Geometric / semantic constants (rect and image band offsets, B-spline degree, partial-wedge sweep) stay as constants in each geom because they describe meaning, not appearance.

**The line runs between meaning and appearance, not between numbers and colours.** `TextDefaults` themes `anchor_x` / `anchor_y` and `ImageDefaults` themes the same pair plus `fit`, `sampling` and `opacity` — all positional or numeric, all things a figure has one opinion about. A band offset is on the other side of the line because ±0.5 on a `RectGeom` *is* the bar-chart reading of the data, not a look.

`Theme::default()`'s built-in `GeomTheme` populates fills / strokes with palette-anchored `Ink`, so a geom draws from its positional channels alone (a point layer from just x and y). `None` remains available to themes that want an aesthetic to require a channel.

## Integration points

- **`PlotComposition`** (`plot/composition.rs`) — holds `theme: Arc<Theme>`. `theme()` / `set_theme()` / `update_theme(closure)` mutate it; `update_theme` clones via `Arc::make_mut`. `effective_theme_for(plot)` produces the per-plot merged theme used at draw.
- **`Plot::theme_override`** (`plot/plot.rs`) — installs a `ThemePart` on a single plot. Merged on top of the composition theme each render via `Theme::merge`.
- **`GeomContext`** (`plot/geom/mod.rs`) — carries `theme: &Theme`. The orchestrator threads the resolved per-plot theme through via `GeomContext::with_theme`. Standalone test callers get a static `Theme::default()` reference.
- **Chrome rendering** (`plot/chrome/`) — axes, legends, panel, strips read from the theme's element trees and palette. `theme.plot.legend_for(variant)` resolves a per-legend variant name to its `LegendTheme`, falling back to `theme.plot.legend` when unregistered.

## Built-in variants

- **`Theme::default()`** — mirrors ggplot2's `theme_gray()`: 11pt base text, white paper / black ink, grey92 panel fill with white grid lines, no axis baseline, grey20 ticks, bold left-aligned title, etc.
- **`Theme::dark()`** — mirrors ggplot2's `theme_dark()`: grey50 panel, grey42 grid at half width, half-width grey20 ticks, near-black strip with grey90 text, paper-filled legend keys — all on the same white canvas as the default. Not a palette inversion; `Theme::invert()` remains the way to get one of those.
- **`Theme::minimal()`** — mirrors ggplot2's `theme_minimal()`: built on `bw()`, then panel fill, border, ticks, strip background and legend key swatches all to `Blank`; only the grey92 grid remains.
- **`Theme::classic()`** — mirrors ggplot2's `theme_classic()`: `bw()` without the border or grid, with black axis baselines and ticks, and the strip border doubled to 1pt.
- **`Theme::bw()`** — mirrors ggplot2's `theme_bw()`: white panel with a grey20 border, grey92 grid, bordered grey85 strip, paper-filled legend keys.
- **`Theme::void()`** — mirrors ggplot2's `theme_void()`: every panel / strip / axis element set to `Blank`, padding and canvas background dropped, title and subtitle margins moved to the top; only data marks and identifying text (titles, legend) render. The table loses its rules along with the rest of the chrome — `table.rules` reset to an all-`Inherit` `TableRules` — and every cell fill and underline blanked, while cell text, the table's data, stays.

Every variant's table derives from `TableTheme::default()` (except `classic()`, below, which starts from `TableTheme::gt()`) — plot-flavored heading text, legend-title-flavored labels, right-aligned stub cells, grey92 body cells, strip-flavored row groups, white body rules (like the grid, the stub separator among them — which also runs through summary and grand summary runs) and no rules around the heading block or the table itself — and is adjusted exactly the way the variant adjusts its plot: `dark()` needs no table edits at all (its restated ramp levels carry the table's named references with the plot's); `bw()` drops the body fill to paper and repoints every rule — the grid-referencing ones and the spanner underline alike — at the `tick` level, the panel border's grey20, at half the default widths, via the `recolor_grid_rules` / `scale_rule_widths` helpers in `builtin.rs`; `minimal()` blanks every cell fill and the spanner underline, keeping only the rules, repointed back at the grid's grey92; `classic()` takes the gt look — ruled, unfilled — with the typography unpinned (`gt_inheriting_text` in `builtin.rs`): text slots and cell text inherit the theme's shared elements, so the table reads in classic's typography, except the body, row-group and summary cells, which keep the default table's rel(0.8) size so every variant's rows space the same; over gt it adds a light 1.5pt rule along the body's top and bottom edges, closing the body box. `TableTheme::gt()` is the named constructor for gt's flat look. The gallery (`cargo run --example theme_gallery`) renders every built-in against one plot-plus-table composition for a side-by-side check.

## Conventions

- **American spelling.** `color`, `gray`, `behavior` (the core `Color` type sets the convention; prose and identifiers follow).
- **Every chrome field must be consumed by chrome.** Hardcoded constants in chrome that bypass the theme are bugs — the theme is the single source of truth at draw time. The only chrome-facing constants are the `*_concrete_defaults()` safety-net values and the `DEFAULT_*_PT` parent values that resolve `Length::Rel` at the bottom of the cascade.
- **`ThemePart` is sparse.** Every field is `Option<>` or `Element::Inherit`; only set what you mean to override. The merge is wholesale per top-level field — a `Some(PerChannel { ... })` on `panel_grid_major` replaces the whole `PerChannel`, not its individual slots. Use `Element::Inherit` inside the `PerChannel` to skip a slot. Three fields merge granularly instead: `palette` (per anchor and per named entry, via `PalettePart`) and `margin` / `padding` (per side, via `MarginPart`).
- **Margins are sparse per side wherever a layer carries them.** `TextElement.margin`, `TableCellTheme.padding`, `ThemePart.margin` / `padding` and the `TableThemePart` padding fields are `MarginPart`, so an override changes one side without restating the other three — the same per-side granularity `RectElement`'s border arrays give borders. Concrete slots that *are* the bottom of a cascade (`Theme.margin` / `padding`, `TableTheme.cell_padding`, `LegendTheme.margin` / `padding`) stay concrete `Margin`.
- **Palette-relative is the default.** New chrome colours should be `ThemeColor::Paper` / `Ink` / `Accent` / `Mix(...)`, not `Fixed(...)`. Fixed colours don't invert.
- **No backwards-facing language in element docs.** Element docs describe current behaviour only; the cascade semantics live here and in module-level docs, not on individual field docstrings.

## Cross-references

- `plot/composition.rs` — `PlotComposition` ownership of `Arc<Theme>` and the `effective_theme_for(plot)` merge.
- `plot/plot.rs` — `Plot::theme_override` per-plot override surface.
- `plot/geom/` — `GeomContext::theme` and the `resolve_*_or_theme` helpers in `plot/geom/resolve.rs`.
- `plot/chrome/` — axis / legend / strip / panel renderers consuming the resolved theme.
- `scales::Locale` — threaded into tick formatting via `scale.format(&value, &theme.locale)`.
