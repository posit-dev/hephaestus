# Filter effects: architecture and support matrix

How filter effects flow through the three levels, what each backend does
with them today, and what comes next. The audience is someone deciding
whether to use, extend, or port the feature — not the end user, who
should never have to read a matrix: anything unsupported degrades to
the unfiltered draw with a warning, never to an error or a wrong color.

## The three levels

1. **Vocabulary** (`agalma::filter`) — the W3C Filter Effects set as pure
   styling data, deliberately richer than any renderer. Themes, plot
   documents and geom/plot/composition builders name effects at this
   level. Documents carry it in a length-framed, skippable codec
   (`src/document/impls_filter.rs`), so a document outruns renderer
   support losslessly.
2. **Conversion** (`hephaestus::filter::resolve_filter`) — the single
   place the supported subset lives. Maps vocabulary primitives onto
   the scene enum, resolving `Length` → device px at render dpi and
   `ThemeColor` against the palette. Fails wholesale — never partially —
   for anything outside the scene enum, including graphs.
3. **Scene enum** (`hephaestus::filter::Filter`) — the intersection
   rule applied to filters: the small set every *rendering* path
   handles honestly. `SceneBuilder::push_filter_layer` carries it;
   backends that render it override, backends that don't take the
   default body (plain layer + `SceneWarning::UnsupportedFilter`).

Filters are one half of the post-processing family; scene mutators
(`scene::mutate`) are the other. A mutator rewrites the op stream —
geometry and paint — *before* rasterisation, so it works identically on
every backend including the vector ones and cannot express a blur; a
filter post-processes the rasterised *result*, so it needs a backend
that can execute it and cannot rewrite a path. The two attach at the
same levels with the same naming (`mutator(…)` beside `filter(…)` on
geoms, plots and the composition); where both attach at the same level,
the mutator nests inside the filter layer, so the filter
post-processes the mutated geometry.

Attachment points at level 1: theme elements (`filter` on text / line /
rect elements, YAML `filter:` key — honored at every draw site: titles
and tick labels, legend text, table cells, axis lines and ticks, grid
lines, panel and legend borders, via `plot::chrome::with_element_filter`
and the `ElementFilterCtx` a flattened style carries to its draw site),
rich-text blocks (`StyleDelta::filter` — markdown code blocks, callout
divs; the whole block — background, border, markers and glyphs — records
once and replays inside one filter layer, so the effect takes the block
as a unit), rich-text **inline spans** (same
field on an inline class — `.censored` blurring a word, `.emph` glowing
letters; each line-fragment paints its glyphs inside one filter layer,
clipped to the fragment's box inflated by the effect's reach),
`GeomBuilder::filter` (group semantics, one layer per geom),
`Plot::filter` (whole plot as one image, unit-drawn in render pass 6f),
`PlotComposition::filter` (the whole figure in one layer).

The fragment is the unit of filtering: a span with a background and a
filter paints the background and the glyphs in the **same** layer, so
the effect applies to their composite — a drop shadow is of the merged
silhouette (chip ∪ letters), never a shadow for the chip plus a second
shadow per glyph. A span wrapping lines is one object per line
fragment, matching how its background already fragments.

One inline-span caveat: **`DropShadowOnly` drops the letters too** —
it is the source-dropping primitive, so inline glow means `drop_shadow`
at zero offset (halo beneath, letters on top), not `drop-shadow-only`
or `glow`, which would leave only the halo. A filter-only span (a class
that changes nothing else) works: spans are attributed by byte range,
not resolved colour.

The rich-block pattern, end to end (also `examples/markdown_measure.rs`,
which renders it as native `feDropShadow` in SVG and rasterised in PNG):

```rust
// A fenced code block in a markdown table cell, with the sheet's
// `code_block` styled to a background plus a shadow.
let mut theme = Theme::default();
theme.text.markdown = Some(true);
let sheet = std::sync::Arc::make_mut(&mut theme.rich_text);
sheet.set(
    "code_block",
    StyleDelta {
        background: Some(ThemeColor::named("panel")),
        filter: Some(agalma::filter::Filter::drop_shadow(
            agalma::pt(3.0),
            agalma::pt(4.0),
            agalma::pt(2.5),
            ThemeColor::alpha(ThemeColor::Ink, 0.35),
        )),
        ..StyleDelta::empty()
    },
);
```

Two lessons from building the example: prefer a translucent shadow
color (`alpha(ink, 0.35)` rather than full ink) — a full-strength
shadow's blur smear dominates a small code box and reads as a dark box
instead of a grey one; and the same `sheet.set("…", …)` pattern works
for any class a markdown div introduces (`:::note` → the `note`
class), so callout boxes get the same treatment with no other change.

## Support matrix

Levels: **native** (real support), **composed** (expressed natively
from primitives the format has), **degraded** (drawn unfiltered with a
warning), **—** (meaningless there).

| Primitive (vocabulary) | Scene enum | Hybrid rasterizer | SVG | PDF | Vello classic |
|---|---|---|---|---|---|
| `gaussian-blur` | ✅ `Blur` | native | native `feGaussianBlur` | degraded | degraded |
| `drop-shadow` | ✅ `DropShadow` | native | native `feDropShadow` | degraded | degraded |
| `drop-shadow-only` | ✅ `DropShadowOnly` | native | composed (`feGaussianBlur`+`feOffset`+`feFlood`+`feComposite in`) | degraded | degraded |
| `offset` | ✅ `Offset` | native | native `feOffset` | degraded | degraded |
| `flood` | ✅ `Flood` | native | native `feFlood` | degraded | degraded |
| CSS color functions (brightness … sepia) | no | blocked² | native `feColorMatrix` / CSS | degraded | degraded |
| `color-matrix` | no | blocked² | native `feColorMatrix` | degraded | degraded |
| `component-transfer` | no | blocked² | native `feComponentTransfer` | degraded | degraded |
| `composite` | no | blocked² | native `feComposite` | degraded³ | degraded |
| `blend` | no | blocked² | native `feBlend` | degraded³ | degraded |
| `convolve-matrix` | no | blocked² | native `feConvolveMatrix` | degraded | degraded |
| `morphology` | no | blocked² | native `feMorphology` | degraded | degraded |
| `turbulence` | no | blocked² | native `feTurbulence` | degraded | degraded |
| `displacement-map` | no | blocked² | native `feDisplacementMap` | degraded | degraded |
| `tile` | no | blocked² | native `feTile` | native¹ | native¹ |
| `inner-glow` | composed⁵ | composed⁵ | composed⁵ | degraded | degraded |

**A semantics note on `flood` and the filter region:** vello_common
computes a filter layer's region from the layer's *content* bounds
(plus the filter's expansion), not from the layer clip — so `Flood` on
the hybrid rasterizer covers what was drawn, and a drop shadow's blur
tail extends past the content by 3σ in every direction. The SVG
backend instead sizes the region from the layer clip (which the
level-1 attachment points inflate by exactly that reach). Where the
two would disagree visibly, the inflated clip is the more generous
region, so SVG is the superset.
| `image` | no | blocked² | native `feImage` | degraded | degraded |
| lighting (diffuse / specular) | no | blocked² | native `feDiffuse/SpecularLighting` | degraded | degraded |
| **graphs** | rejected at resolve | blocked² | native `<filter>` chains | degraded | degraded |
| beyond SVG (ggfx-style: inner glow, bloom, dither, …) | vocabulary has room | hephaestus-side composition⁴ | composed where possible | degraded | degraded |

¹ Could be expressed without any filter machinery (a translate / a
pattern tile / a solid fill), so "native" is cheap if ever needed.
² Not implemented in `vello_common` 0.2 — the hybrid rasterizer cannot
execute it today, and the scene enum follows the rasterizer's set.
³ PDF's imaging model fixes source-over; `/BM` selects blend functions
but there is no general Porter-Duff compositing — same limitation that
already produces `UnsupportedCompose`.
⁴ A filter hephaestus decomposes into passes the rasterizer *does*
have. Blocked on graph execution or hand-rolled multi-pass work.
⁵ Not a scene primitive and not an SVG one: composed at authoring
time from primitives every level already has — stroke the shape's
outline with the glow color, blur the stroke, clip the result to the
silhouette — so the outward half of the blur is cut and the color
fades inward from the edge. The composition exists at two attachment
points. Element fills compose it in `plot::chrome::fill_with_filter`,
which has the path in hand. Geoms compose it in the plot's render
funnel (`plot::chrome::draw_geom_inner_glow`): the silhouette is the
union of the geom's marks, which exists as no declared path, so the
geom draws into a `RecordingScene` first, the recording's fill paths
*are* the silhouette, the plain draw is replayed (pick scopes
intact), and one blur layer strokes those paths clipped to their
union — one layer per geom, so a bar chart of chiseled bars costs one
scratch texture, not one per bar. Fill-path geoms (`RectGeom`,
`PointGeom`, `PolygonGeom`, …) get a true inner glow this way; a geom
that draws no fills (a pure text or line geom) has no silhouette and
reports unsupported while drawing plain. Whole plots stay
unsupported: their silhouette is layout, not geometry. The spec
recipe (invert alpha → blur → composite-in) stays blocked on graph
support, and would give a cleaner edge profile; the stroke recipe's
profile is a Gaussian falloff centered on the outline, which reads
the same at plot scales.

The WebGL client (`crates/hephaestus-wasm`, `webgl` feature) shares the
hybrid backend's replay `Writer` and inherits this matrix; it compiles
the filter path but has not been pixel-tested in a browser.

## Why some cells say "degraded" and not "emulated"

A blur or shadow is *raster* post-processing. PDF could only show it by
rasterizing the filtered group into an embedded image — requiring a
rasterizer inside a build whose entire point is fixed vector output.
Degrading to the unfiltered drawing plus a `PdfWarning` is the honest
answer there, the same one the backend gives sweep gradients.

## The next tranche for the scene enum

**Landed: `DropShadowOnly`, `Offset`, `Flood`.** `DropShadowOnly` came
first for the reason above: a colored shadow without its source is a
**glow**, the emphasis effect (ggfx's `with_glow`), and agalma gained
the `glow(std_dev, color)` spelling (plus `glow(…)` in theme YAML)
that maps onto it. The SVG backend emits it *composed* —
`feGaussianBlur` over `SourceAlpha` + `feOffset` + `feFlood` +
`feComposite operator="in"` — with `result` names on the chain kept
explicit for the editor the file is meant to be opened in. `Offset`
and `Flood` landed alongside as graph infrastructure: standalone they
are a translate and a solid fill, so their value is as building
blocks. PDF and vello-classic degrade all three, as ever.

**Defer until `vello_common` grows: color-matrix and the CSS color
functions** (`grayscale`, `brightness`, `contrast`, `saturate`, …) —
the muted-context effect family, genuinely wanted for de-emphasis that
is not blur. Two honest paths when the time comes: wait for upstream
(their filter-effects module lists color-matrix as designed), or
implement the matrix pass hephaestus-side (it is a separable-free,
single-texture fragment op — the cheapest filter family to own).
Nothing stops an interim state where SVG emits `feColorMatrix`
natively and the rasterizers degrade with warnings, but adding a scene
variant only one backend honors should be a deliberate decision, not an
accident of the next SVG task.

**Defer: everything else.** Morphology, turbulence, displacement,
lighting, convolve, composite/blend, graphs — no upstream execution,
no pressing viz use case identified yet. The vocabulary carries them
already; documents and themes can describe them; the matrix above is
their dashboard.

## Invariants to keep

- The scene enum never contains a variant the hybrid rasterizer cannot
  execute (its practical meaning: today, implemented in
  `vello_common`), *unless* a release note documents a deliberate
  SVG-first interim.
- Degradation is always the whole effect dropped plus a warning —
  never a partial graph, never an approximation that changes colors.
- The clip of a filter layer bounds the filtered *result*, so every
  level-1 attachment inflates the clip by the filter's reach
  (`plot::chrome::filter_clip`).
- New vocabulary stays data-first in agalma; new renderability lands
  in the scene enum via `convert_filter` in `backend/hybrid/mod.rs`
  and the SVG def emitter, with the matrix in this file updated in the
  same commit.
