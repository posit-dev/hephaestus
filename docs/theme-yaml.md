# Theme YAML format

A hand-authorable YAML format for specifying a `Theme` or `ThemePart`.
Status: **prototype implemented** — the loader and exporter live in
`src/plot/theme/yaml/` behind the `theme-yaml` cargo feature
(`load_theme` / `load_theme_file` / `export_theme` /
`export_theme_diff`).

## Goals

1. **Mirror the internal representation.** The YAML tree is isomorphic
   to `ThemePart` / `PlotThemePart` / `TableThemePart`: same field
   names (minus `_pt` suffixes, since units live in the values), same
   cascade structure, same sparse semantics. Anyone who knows the Rust
   structs can predict the YAML, and vice versa.
2. **Make inheritance visible.** Omission means "no opinion" — the
   value falls through the cascade. The format never requires
   restating inherited values, and the two non-obvious internal states
   (`Element::Blank`, and *where* in a container cascade a value sits)
   get explicit syntax.
3. **Maximize hand-editing ergonomics.** The common cases — a color, a
   length, a margin, "hide this" — are single scalars. Nested maps
   remain available for everything, but no common case requires one.

## Core rules

### A file is a `ThemePart`

Every file deserializes into a sparse `ThemePart`. Loading produces a
concrete `Theme` by merging the part over a base:

- No `extends` key → merged over `Theme::default()`.
- `extends: <name>` → merged over that built-in variant (`default`,
  `dark`, `minimal`, `classic`, `bw`, `void`).
- `extends: <path>` → merged over another theme file (relative to the
  extending file), resolved recursively. Cycles are a load error.

Multi-file themes are a local-development convenience. Sharing a theme
means shipping its **flattened** form: the export's *full* shape (see
"Export" under Notes) resolves the `extends` chain and emits one
self-contained file, which is also what a `theme bundle` CLI step
would produce.

### Three states for every element slot

Every slot holding an `Element<T>` has exactly three states, spelled:

| YAML | internal |
|---|---|
| key absent | `Element::Inherit` — no opinion, falls through |
| `slot: inherit` | `Element::Inherit`, spelled out — resets the slot against a base that sets it |
| `slot: blank` | `Element::Blank` — hide, never falls through |
| `slot: { …map… }` | `Element::Set(T)` — per-field merge over the parent |

Omission and `inherit` are the same state; the word exists because a
file is always merged over a base, and omission keeps the *base's*
slot. A theme that wants `Inherit` where its base has `Set` or
`Blank` must say so — this is also the spelling the exporter emits
for exactly that state.

YAML `null` is an **error** everywhere. It reads as "unset," which
omission already says, and the one place a meaningful "no value" is
needed — `Option<ThemeColor>` *fields* like `RectElement::fill` — gets
an explicit word instead: `fill: none`. `none` is the
"transparent / not rendered" terminal value; an omitted `fill` is a
cascade hole. This mirrors the `Some(None)` vs `None` distinction the
Rust cascade relies on, without exposing YAML readers to it.

### Blanking whole subtrees

Any subtree that *contains* element slots — a container like `axis` or
`strip`, or a struct like `legend` — may itself be set to `blank`,
which the loader expands to `blank` on every element slot inside it,
recursively:

```yaml
plot:
  axis: blank                  # every axis, both channels, both sides
```

Non-element fields (lengths, locations) are untouched — they are
inert once nothing draws. Exemptions fall out of the cascade for
free: resolution walks most-specific-first and stops at the first
non-`Inherit` layer, so a `Set` deeper down wins over the blank above
it —

```yaml
plot:
  axis:
    blank: true                        # every axis…
    x:
      bottom: { title: { size: 1x } }  # …except the bottom title
```

Inside a container map, `blank: true` is the same subtree-blank
sugar in a form that allows sibling keys; the ordinary keys beside it
are the exemptions.

### Palette merging is additive

The one place the internal `ThemePart` merge is wholesale — `palette`
— is deep-merged at the format level, because a file that extends
`minimal` and adds one brand color must not wipe the base's `named`
ramp:

- `paper` / `ink` / `accent` merge individually — the child overrides
  only the anchors it names.
- `named` merges per entry — new names are added; an existing name
  replaces just that definition. Other base entries survive.
- Override entries resolve against the **merged** palette:
  `panel: mix(paper, ink, 0.15)` reads the child's merged anchors, and
  entries referencing `panel` (e.g. the default summary fill) pick up
  the new level — the same semantics as `Palette::set_named`.
- A **self-reference reads the base definition**: `panel: mix(panel,
  ink, 0.15)` darkens the *inherited* `panel`; the loader substitutes
  the base's definition for the self-reference before inserting the
  override. One level only — mutual references between two entries are
  cycles and are load **errors** (the format fails fast where the
  runtime would fall back to `ink`).
- `named: { panel: none }` removes an entry the base defined
  (reserved; only meaningful under `extends`).

The loader deep-merges the child's `palette` block onto the resolved
base palette and hands the result to `ThemePart.palette` as a single
wholesale replacement — the internal representation does not change.

### Field naming

YAML keys are the Rust field names with unit suffixes dropped —
`size` for `size_pt`, `width` for `linewidth_pt` — because the unit is
carried by the value's micro-grammar. Snake_case throughout; enum
values are lowercase strings (kebab-case if a multi-word value is
ever added).

Where the Rust side names a flat family with a common prefix, YAML
groups it under that prefix instead — the expansion back to the flat
field is mechanical and unambiguous:

| YAML | Rust field |
|---|---|
| `plot.panel.background` / `.border` | `PlotTheme::panel_background` / `panel_border` |
| `plot.panel.grid.major` / `.minor` | `PlotTheme::panel_grid_major` / `panel_grid_minor` |
| `plot.strip.background` / `.text` / `.padding` | `PlotTheme::strip_background` / `strip_text` / `strip_padding` |
| `plot.legend.spacing` / `.gap` | `PlotTheme::legend_spacing` / `legend_gap` |
| `plot.legend.text` | `LegendTheme::axis.text` (sugar — see note) |

Grouping is applied only where the prefix is a real noun and the
mapping is one-to-one; everything else keeps the flat field name.

`legend.text` deserves a word: internally the legend's key labels are
the `text` slot of the `AxisTheme` the legend reuses, because "thicker
tick marks everywhere" should reach legend bar ticks too. That reuse
is an implementation detail and shouldn't spill into authoring, so the
format spells it `legend.text`; `legend.axis` remains available for
the rest of the shared axis surface (tick lengths, tick gap).

Unknown keys are hard errors, with a suggestion ("did you mean
`panel.border`?"). Unknown palette names are errors at load, not the
silent `ink` fallback the runtime uses — the format is hand-authored
and typos must fail fast.

## Scalar micro-grammars

Every scalar has a verbose map equivalent; the scalars exist because a
theme file where every color is a three-line map is one nobody edits
by hand.

### Length

| YAML | internal |
|---|---|
| `11`, `11pt` | `Length::Abs(11.0)` |
| `1.2x` | `Length::Rel(1.2)` |
| `{ abs: 11 }`, `{ rel: 1.2 }` | explicit fallback forms |

Bare numbers are pt, not multipliers — pt is the safer misreading, and
relatives must say so. `x` reads as "times the parent."

Simple arithmetic is allowed and constant-folds at parse time:
`0.5 * 11pt`, `2 * 5.5pt`, `(4pt + 1pt) / 2`. The grammar is literals,
`+ - * /` and parentheses over one optional unit suffix, always
reducing to a single `Abs` or `Rel`. This exists for hand editing
("half of what it was") without head-math; it is not a variable
system. (Additive *relative* sizes like "+5pt over the parent" have
no internal representation — `Length` is exactly `Abs | Rel` — and
are out of scope.)

### Color

One string grammar covering every `ThemeColor` variant:

| YAML | internal |
|---|---|
| `#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa` | `Fixed(Color)` |
| `paper`, `ink`, `accent` | the anchor variants |
| any other bare identifier | `Named(name)` — see the lookup order below |
| `named(panel)` | `Named("panel")`, explicit escape hatch |
| `mix(a, b, 0.4)` | `Mix(a, b, t, Srgb)` — args are any color expression |
| `mix(a, b, 0.4, oklab)` | `Mix` in the named `ColorSpace` (trailing, optional) |
| `alpha(ink, 0.5)` | `Alpha(inner, 0.5)` |
| `none` | "no color" (only on `Option<ThemeColor>` fields) |

A bare identifier in color position resolves in this order: palette
anchor (`paper` / `ink` / `accent`) → entry of the effective palette's
`named` map → CSS color keyword (`dodgerblue`, `forestgreen`, …; the
`css_color` list the rich-text module already ships) → load error.
`named(x)` survives as the explicit form for a palette entry whose
name collides with a CSS keyword — palette entries win the collision,
so the escape is only for readability. One caveat: a *typo'd* palette
name that happens to be a CSS keyword resolves to that keyword rather
than erroring; genuinely unknown names are hard errors at load.

Function arguments are themselves color expressions, so names work
bare everywhere uniformly: `mix(panel, ink, 0.15)`.

### Margin

CSS shorthand over `Length` entries: `5pt` (all sides),
`[v, h]`, `[top, h, bottom]`, `[top, right, bottom, left]`, or a map
`{ top: 5pt, left: 0 }` where omitted sides inherit. The word
`inherit` is allowed per side (`[0, 0, inherit, 0]`) to say so
explicitly, and the map form accepts an `any` key as the default for
sides not named: `{ any: 5pt, bottom: 11pt }` → `[5, 5, 11, 5]`.
Entries may be relative: `[0, 0, 0.5x, 0]`.

### Font

`FontSpec` maps one-to-one:

```yaml
font:
  family: "Inter"            # or a comma-separated string, split on commas
  weight: 600                # 100..=900, or names: thin … regular, bold, black
  width: 87.5                # percentage, or names: condensed, expanded, …
  style: italic              # normal | italic | oblique, or { oblique: 10deg }
  features: { tnum: true, smcp: false }    # OpenType feature tags
  variations: { opsz: 14 }                 # variable-font axes
```

Each field cascades independently, as in `FontSpec::cascade`;
`features` / `variations` merge per tag.

### Line and rect elements

`LineElement`: `color`, `width`, `linetype`, `style`, `cap`, `join`.

`linetype` accepts the named patterns (`solid`, `dashed`, `dotted`,
`dashdot`) or an inline step list: `[4pt, 2pt]` for plain dashes, or
`[{ dash: 4pt }, { dot: 1pt }]` mapping to `LinetypeStep` entries.

`RectElement` adds `fill` and `corner_radius`, plus per-side border
overrides for its four `[top, right, bottom, left]` arrays, under a
`sides` key (named to stay out of the way of the `border` element
slots, as in `panel.border`):

```yaml
panel:
  border:
    color: ink
    width: 1pt
    sides:
      bottom:
        width: 2pt
        style: double
```

Each of `width`, `color`, `linetype` and `style` inside `sides` may
also take a margin-style shorthand list instead of a per-side map,
expanded in `[top, right, bottom, left]` order:

```yaml
panel:
  border:
    sides:
      width: [0, 1pt]         # top/bottom 0, left/right 1pt
```

A side that is absent from `sides` falls back to the scalar fields,
exactly like a `None` slot in the internal arrays — including the
re-anchoring rule (a layer that sets a scalar width re-anchors its
unset sides).

### Enums

Lowercase strings: `align: start | center | end`,
`valign: top | middle | bottom`, `angle: along | across | 45`
(degrees, bare number), `style: single | double`,
`cap: butt | round | square`, `join: miter | round | bevel`,
`text_align_to: panel | edge`,
`title_location` / `label_location: outside | inside`,
`direction: auto | horizontal | vertical`,
`fit: stretch | cover | contain`, `sampling: nearest | bilinear`.

`text_align_to` maps `panel` → `AlignTo::Panel` (align to the panel
column) and `edge` → `AlignTo::Edge` (align to the figure edge, i.e.
the full plot interior). `angle: along | across` needs no context from
the author: the chrome renderer supplies the surface's baseline
direction at draw time (0° / 90° on straight axis sides, the arc
tangent on polar baselines).

## Cascade containers

Containers read as nested maps with semantic names — never raw
indices.

**`PerChannel<T>`** (grids): `{ all, x, y }`. `theta` / `radius` are
accepted as aliases for `x` / `y` in polar contexts and resolve to the
same channels.

**`Sided<T>`** (strips): `{ all, x: { top, bottom }, y: { left, right } }`.
Side keys may also appear directly under `all` for the common
"every bottom strip" case; a side key under `all` is sugar for the two
`(channel, side)` slots on that side.

**`PerAxis`**: `all` / `x` / `y` / `x.bottom` etc., each holding an
`AxisTheme` partial whose fields merge per-field, matching
`PerAxis::resolve`:

```yaml
plot:
  axis:
    all:
      ticks: { width: 2pt }        # every axis, both projections
      text: { size: 0.85x }
    x:
      title: { margin: [1x, 0, 0, 0] }
      bottom:
        title: blank               # just the bottom axis title
```

`AxisTheme` fields: `title`, `text`, `line`, `ticks`, `ticks_minor`
(element slots) plus `tick_length`, `tick_length_minor`, `tick_gap`,
`title_gap` (Lengths; negative tick lengths point inward) and
`title_location`, `label_location`. The two gaps are ggplot2's axis
text and axis title *margins*, promoted to explicit slots: `tick_gap`
is the space between a tick mark's end and its label, `title_gap`
between the label rail and the title. (Text elements in this theme
carry no padding — spacing that would be padding lives in named gaps
like these.)

**`Alternating<T>`** (table rows / columns): `{ all, odd, even }`,
each a sparse layer merging per field.

**`legend_variants`**: a name → `LegendTheme` map; entries merge over
`plot.legend` per field, so a variant only states its differences.

### Table rules

`table.rules` is the least obvious part of the theme, so one
paragraph. Each region carries a `RegionRules` with three slots:
`horizontal` and `vertical` are `LineElement`s drawn at **interior**
edges between two cells of the same region (their `width` is the rule
thickness); `frame` is a `RectElement` whose per-side borders claim
the region's outer boundary. Regions inherit through a fixed cascade
— `stub` → `body`, `summary` → `body`, `grand_summary` → `summary`,
everything → `all` — so a width set on `body.horizontal` would appear
between summary rows too, unless the summary region pins its own; that
is why the default theme carries explicit `horizontal: { width: 0 }`
on the summary regions: an explicit `Set`, not an omission, so the
body's hairline can't cascade through.

One `stub_head` covers both plain row labels and group stubs (row
groups are styled through the separate `row_group` cell theme and rule
region); splitting the two was considered and rejected — a consumer
that needs the distinction has the cell's structural role at render
time.

## Worked example

```yaml
extends: minimal

palette:
  accent: "#d55e00"
  named:
    brand: "#e53e3e"
    grid: mix(paper, ink, 0.08)

text:
  font: { family: "Source Sans 3" }
  size: 10pt

title:
  font: { weight: 700 }
  size: 1.4x

plot:
  panel:
    grid:
      major:
        x: blank                 # hide vertical majors only
  axis:
    x:
      bottom: { title: blank }
  legend:
    title: { font: { weight: 600 } }
  geom:
    point: { stroke: accent, size: 2.5 }
    line: { width: 1.5pt }

table:
  rules:
    body:
      frame:
        sides:
          bottom: { width: 1.5pt, color: ink }
```

## The default theme, serialized

This is `Theme::default()` written in the format — a file with no
`extends` that fully populates the part. It doubles as the reference
for every key the format accepts. Fields whose value equals the
per-type concrete-default safety net are included anyway: a full-theme
file must not depend on those constants, since it is the thing that
would replace them.

```yaml
# Theme::default() — mirrors ggplot2's theme_gray().

palette:
  paper: "#ffffff"
  ink: "#000000"
  accent: "#3373d9"            # rgb(0.20, 0.45, 0.85)
  named:                       # the theme_gray ramp, as paper→ink mixes
    panel: mix(paper, ink, 0.08)      # grey92
    strip: mix(paper, ink, 0.15)      # grey85
    strip_text: mix(paper, ink, 0.9)  # grey10
    tick: mix(paper, ink, 0.8)        # grey20
    tick_text: mix(paper, ink, 0.7)   # grey30
    grid: mix(paper, ink, 0.0)        # paper

# ── Root elements ────────────────────────────────────────────────
text:
  color: ink
  size: 11pt
  align: center
  valign: middle
  angle: 0
  lineheight: 1.2x
  tracking: 0
  underline: false
  strikethrough: false
  margin: 0
  # text_stroke omitted: None is the terminal "fill only" value.
  # text_linewidth is inert without a stroke color, so it is
  # omitted too (its concrete default is 1pt).
  markdown: false

line:
  color: ink
  width: 1pt
  linetype: solid
  style: single
  cap: butt
  join: miter

rect:                          # deliberately border- and fill-inert
  linetype: solid              # cascades dash / style / radius only;
  style: single                # a border exists only where an element
  corner_radius: 0             # sets both its color and its width

# ── Titles ───────────────────────────────────────────────────────
title:
  size: 1.2x
  font: { weight: bold }
  align: start
  valign: top
  margin: [0, 0, 5.5pt, 0]     # half_line below

subtitle:
  align: start
  valign: top
  margin: [0, 0, 5.5pt, 0]

caption:
  size: 0.8x
  align: end
  valign: top
  margin: [5.5pt, 0, 0, 0]

text_align_to: panel

background:
  fill: paper
  width: 0                     # border suppressed by zero width

margin: 0
padding: 5.5pt                 # half_line, all sides

# ── Plot sub-theme ───────────────────────────────────────────────
plot:
  panel:
    background:
      fill: panel
      width: 0
    border: blank
    grid:
      major:
        all: { color: grid, width: 0.5pt }
      minor:
        all: { color: grid, width: 0.25pt }

  axis:
    all:
      title:
        size: 11pt
        angle: along
        color: ink
      text:
        size: 0.8x
        color: tick_text
      line: blank              # theme_gray has no axis baseline
      ticks: { color: tick, width: 1pt }
      ticks_minor: { color: tick, width: 1pt }
      tick_length: 2.75pt
      tick_length_minor: 1.375pt
      tick_gap: 2.2pt
      title_gap: 2.75pt
      title_location: outside
      label_location: outside

  legend:
    background: blank
    margin: 0
    padding: 6pt
    direction: auto
    axis:                      # no baseline, no ticks on legends
      line: blank
      ticks: blank
      ticks_minor: blank
    key:
      frame: { fill: panel, width: 0 }
      width: 15.84pt           # 1.2 lines at 11pt × 1.2 lineheight
      height: 15.84pt
      spacing: 4pt
    bar:
      length: 100pt
      width: 15.84pt
      frame:
        fill: none             # the bar's own gradient fills it
    spacing: 10pt              # legend ↔ legend
    gap: 10pt                  # panel ↔ legend

  strip:
    background:
      all: { fill: strip, width: 0 }
    text:
      all:
        size: 0.8x
        color: strip_text
        angle: along           # follows the panel edge
    padding: 5.5pt

  # Populated with palette-anchored ink, so a geom draws from its
  # positional channels alone — a point layer from just x and y.
  # `none` remains available to themes that want an aesthetic to
  # require a channel (the "channel-or-nothing" semantic).
  geom:
    point:
      size: 5pt
      shape: circle
      fill: ink
      stroke: none
      stroke_width: 1pt
    line:    { stroke: ink, width: 1pt, cap: butt, join: miter }
    segment: { stroke: ink, width: 1pt, cap: butt, join: miter }
    bspline: { stroke: ink, width: 1pt, cap: butt, join: miter }
    polygon: { fill: ink, stroke: none, width: 1pt, cap: butt, join: miter }
    rect:    { fill: ink, stroke: none, width: 1pt, cap: butt, join: miter }
    ellipse: { fill: ink, stroke: none, width: 1pt, cap: butt, join: miter }
    wedge:   { fill: ink, stroke: none, width: 1pt, cap: butt, join: miter }
    ribbon:  { fill: ink, stroke: none, width: 1pt, cap: butt, join: miter }
    ribbon_bspline: { fill: ink, stroke: none, width: 1pt, cap: butt, join: miter }
    text:
      size: 12pt
      weight: 400
      fill: ink
      anchor_x: 0.5
      anchor_y: 0.5
      bg_fill: none
      bg_stroke: none
      bg_linewidth: 1pt
      tracking: 0
      underline: false
      strikethrough: false
      text_stroke: none
      text_linewidth: 1pt
      markdown: false
    text_fit:
      min_font: 6pt
      max_font: 96pt
      weight: 400
      fill: ink
      bg_fill: none
      bg_stroke: none
      bg_linewidth: 1pt
      tracking: 0
      underline: false
      strikethrough: false
      text_stroke: none
      text_linewidth: 1pt
      markdown: false
    text_path:
      # same as `text`
      size: 12pt
      weight: 400
      fill: ink
      anchor_x: 0.5
      anchor_y: 0.5
      bg_fill: none
      bg_stroke: none
      bg_linewidth: 1pt
      tracking: 0
      underline: false
      strikethrough: false
      text_stroke: none
      text_linewidth: 1pt
      markdown: false
    image:
      anchor_x: 0.5
      anchor_y: 0.5
      fit: stretch
      sampling: bilinear
      opacity: 1.0
    marker_outline: 0.5pt

# ── Table sub-theme ──────────────────────────────────────────────
table:
  # title / subtitle / caption omitted: Inherit — they read exactly
  # like the shared theme slots above.
  footnote:
    size: 0.9x
    align: start
    margin: 0

  heading:
    all:
      text: { color: ink }       # children inherit the colour
      padding: [3pt, 3.75pt]
    spanner:
      text: { valign: bottom }
      background:
        color: strip
        width: 0
        sides:
          bottom: { width: 1.5pt }
    column_label:
      text: { valign: bottom }
      padding: 3.75pt
    stub_head:
      text: { valign: bottom }

  body:
    all:
      text: { color: ink, size: 0.8x, align: start }
      background: { fill: panel }
    # odd / even omitted — no striping by default
  columns: {}                  # no per-column parity layers

  stub:
    text: { align: end }

  row_group:
    text: { size: 0.8x, color: strip_text, align: start }
    background: { fill: strip }

  summary:
    text: { color: ink, align: start, font: { style: italic } }
    background: { fill: mix(panel, paper, 0.5) }   # grey96

  grand_summary: {}            # reads as a summary; boxed by its rule

  rules:
    all:
      # No outer box — an explicit zero width, not `blank`, so region
      # frames can still cascade through.
      frame: { width: 0 }
    header:  { frame: { width: 0, sides: { width: [0, 0, 0, 0] } } }
    labels:  { frame: { width: 0, sides: { width: [0, 0, 0, 0] } } }
    stub:
      vertical: { color: grid, width: 1.5pt }
      frame:
        sides:
          top:    { width: 0 }
          right:  { width: 1.5pt, color: grid }
          left:   { width: 0 }
    body:
      horizontal: { color: grid, width: 0.75pt }
      vertical: { width: 0 }   # pinned off — an explicit Set
      frame: { width: 0, sides: { width: [0, 0, 0, 0] } }   # no box around the body
    summary:
      horizontal: { width: 0 } # nothing between summary rows
      frame:
        sides:
          top:    { width: 1.5pt, color: grid }
          bottom: { width: 1.5pt, color: grid }
    grand_summary:
      horizontal: { width: 0 }
      frame:
        sides:
          top:    { width: 1.5pt, color: strip }
          bottom: { width: 1.5pt, color: strip }
    footer:
      frame: blank             # nothing may claim those edges
    row_group:
      horizontal: { color: grid, width: 1.5pt }

  cell_padding: [6pt, 3.75pt]
  title_padding: [3pt, 3.75pt]
  subtitle_padding: [3pt, 3.75pt]
  caption_padding: [3pt, 3.75pt]
  footnote_padding: [3pt, 3.75pt]
  halign: start
  valign: top
  spanner_gap: 6pt
```

## Rich text style sheets

`Theme::rich_text` is a `RichTextStyleSheet`: a selector name →
`StyleDelta` map, where each `StyleDelta` is a sparse overlay with the
same omission-means-inherit semantics as the theme elements. The YAML
form is therefore one map under the top-level `rich_text` key:

```yaml
rich_text:
  base: default                # or `empty` — see below
  selectors:
    strong: { weight: 800 }
    code:
      background: panel
    .warning:                  # `{.warning …}` spans and `:::warning` divs
      color: "#b91c1c"
      background: mix(paper, "#b91c1c", 0.06)
      padding: [0.25em, 0.5em]
    #name: { color: accent }   # `{#name …}` ids share the map verbatim
```

### Base sheet

`base: default` (the default when `base` is omitted) starts from
`RichTextStyleSheet::new()` — the marquee-parity sheet — and each
selector entry **overlays** the matching delta per field, exactly like
`StyleDelta::overlay`: fields the entry sets win, fields it omits keep
the base sheet's value. A selector the base doesn't define is added;
an entry of `none` removes one the base defines
(`selectors: { h1: none }`). `base: empty` starts from
`RichTextStyleSheet::empty()`, for full manual control.

This mirrors the palette rule: a theme file that tweaks `strong` must
not wipe the heading ramp.

### Selector keys

Any reserved name (`base`, the inline tags `em`, `strong`,
`underline`, `del`, `code`, `sup`, `sub`, `link`, `outline`, the
block tags `paragraph`, `h1`..`h6`, `block_quote`, `list`,
`list_ordered`, `list_item`, `list_item_body`, `code_block`, `hr`,
and `img` / `broken_image`), plus custom `.class` and `#id` keys —
kept verbatim, leading dot / hash included, matching how the parser
looks them up.

### Delta fields

Every `StyleDelta` field, with `_pt` / `_width` suffixes folded into
the value units as elsewhere:

Glyph level: `family`, `weight`, `italic`, `width` (font-width
ratio), `size`, `color`, `tracking` (bare number, 1/1000 em),
`underline`, `strikethrough`, `baseline`, `text_stroke`,
`text_stroke_width`, `features`.

Block level: `lineheight`, `align`, `text_direction`
(`auto | ltr | rtl`), `indent`, `hanging`, `margin`, `padding`,
`background`, `border_color`, `border_width`, `border_radius`,
`border_type` (a linetype), `bullet` (a list of marker strings,
indexed by nesting depth and cycling; `[]` suppresses the bullet at
every depth, `[""]` at one depth), `skip_inherit` (a list of field
names that read the grandparent instead of the parent:
`skip_inherit: [size]`).

### Rich lengths — marquee's four units

Inside `rich_text`, lengths are `LengthSpec`s, a different vocabulary
from the theme's `Length`. The suffix picks the unit:

| YAML | internal | resolves against |
|---|---|---|
| `11pt` | `Pt(11.0)` | — (absolute) |
| `0.85x` | `Relative(0.85)` | parent's value of the same field |
| `1em` | `Em(1.0)` | the element's own resolved size |
| `1rem` | `Rem(1.0)` | the run's base size |

The `x` suffix means `Relative` here (not `Length::Rel`) — the same
"times the parent" reading, a different type underneath. Margins and
per-side fields (`border_width`) take the same CSS shorthand as theme
margins, over these units. `lineheight` is a bare multiplier (`1.2`)
or `Npt`. The constant-folding arithmetic from the theme length
grammar (`0.5 * 11pt`) applies here too, over all four units.

### The default sheet, serialized

What `base: default` starts from (and what omitting `rich_text` on a
theme leaves in place). Shown here as the reference, including the
deliberately empty `base` selector:

```yaml
rich_text:
  selectors:
    base: {}

    # ── Inline ──
    em: { italic: true }
    strong: { weight: 700 }
    underline: { underline: true }
    del: { strikethrough: true }
    code:
      family: monospace
      size: 0.85x
      background: mix(paper, ink, 0.07)
      padding: [0.1875rem]          # 3/16 rem, all sides
      border_radius: 0.1875rem
    sup:
      size: 0.5em
      baseline: 1em
      skip_inherit: [size]          # x^a^^b^ keeps b at a's size
    sub:
      size: 0.5em
      baseline: -0.2em
      skip_inherit: [size]
    link: { color: accent }
    outline:
      color: paper
      text_stroke: ink
      text_stroke_width: 0.0625rem  # 1/16 rem

    # ── Headings ──
    # h1 and h2 share everything but size: bold, tight line height,
    # an em of space above and a rem below, plus a hairline rule under
    # the text. h3–h5 drop the rule; h6 additionally greys out.
    h1: &h-rule
      size: 2.25x
      weight: 700
      lineheight: 1.2
      margin: [1em, 0, 1rem, 0]
      border_color: mix(paper, ink, 0.07)
      border_width: [0, 0, 0.0625rem, 0]   # hairline rule below
      padding: [0, 0, 0.3em, 0]
    h2: { <<: *h-rule, size: 1.75x }
    h3: &h-plain
      size: 1.5x
      weight: 700
      lineheight: 1.2
      margin: [1em, 0, 1rem, 0]
    h4: { <<: *h-plain, size: 1.25x }
    h5: { <<: *h-plain, size: 1.0x }
    h6:
      <<: *h-plain
      size: 1.0x
      color: mix(paper, ink, 0.53)

    # ── Blocks ──
    paragraph:
      margin: [0, 0, 1rem, 0]
    block_quote:
      color: mix(paper, ink, 0.53)
      border_color: mix(paper, ink, 0.2)
      border_width: [0, 0, 0, 0.25rem]     # start-side bar
      padding: [0, 0, 0, 1em]
      margin: [1rem, 0]
    list: &list-box
      margin: [1rem, 0]
      padding: [0, 0, 0, 2em]              # markers draw into the gutter
    list_ordered: *list-box
    list_item:
      bullet: ["•", "◦", "▪", "▫", "‣", "⁃"]
    list_item_body: {}
    code_block:
      family: monospace
      size: 0.85x
      lineheight: 1.45
      background: mix(paper, ink, 0.07)
      padding: 1em
      border_radius: 0.1875rem
      margin: [1rem, 0]
    img: { align: center }
    broken_image:
      border_color: "#000000"
      border_width: 3pt
      color: "#ff0000"
      text_stroke_width: 1.5pt
    hr:
      border_color: mix(paper, ink, 0.07)
      border_width: [0, 0, 0.0625rem, 0]
      margin: [1rem, 0]
```

Note: the YAML anchors (`&h-rule`, `*h-plain`, …) are standard YAML
merge-key shorthand, used here because the sheet genuinely repeats
itself; they are a YAML feature, not part of the format spec, and the
loader sees only the expanded maps.

## Notes and open questions

- **Quote color expressions inside flow maps.** YAML terminates a
  plain scalar at `, ` inside `{ … }` flow mappings, so
  `{ fill: mix(panel, paper, 0.5) }` does not parse as one value —
  spell it `{ fill: "mix(panel, paper, 0.5)" }`. Block-style entries
  (`fill: mix(panel, paper, 0.5)` on its own line) need no quoting.
- **The loader bakes the cascade.** It resolves the `extends` chain
  first, then applies every slot onto the working theme with the
  same per-field merge the runtime cascade uses, so wholesale
  internal fields (`legend`, `geom`, `heading`, …) still honor
  omission-means-inherit at load time. Subtree `blank` expands to the
  most-specific cascade layers, which is what lets a deeper `Set`
  read as an exemption (`axis: { blank: true, x: { bottom: { title:
  … } } }`) — the internal per-field cascade would let a `Blank` at
  a parent layer veto it otherwise.
- **`serde_yaml` is deprecated upstream.** The prototype uses it
  (0.9) because it is the battle-tested option and compiles on the
  crate's MSRV; swapping the parser crate later touches only
  `value.rs` — the micro-grammars are hand-written and crate-agnostic.

- **`locale`** — a plain string (`de-DE`), held and passed through
  unparsed for now. Nothing consumes it yet; a structured form (map of
  `Locale` fields) can be added later without invalidating the string
  form, since the two are distinguishable by type.
- **Export (`Theme → YAML`).** Implemented as `export_theme` (full:
  the whole resolved theme, no `extends` — self-contained, what a GUI
  theme editor wants for round-tripping) and `export_theme_diff`
  (only the fields differing from a named base, emitted with
  `extends` — what a GUI writes when the user started from `bw` and
  moved two sliders). Emission is canonical key order with the
  default-theme serialization above as the layout reference; comments
  are not preserved. Three losses are inherent to the format:
  concrete colors emit as 8-bit hex and quantize on re-load; clearing
  a *field* the base sets has no spelling (an `Inherit` slot has one
  — `slot: inherit` — but a `None` field inside a `Set` does not, so
  e.g. `classic()`'s unpinned table colors round-trip to the base's
  values, which resolve identically at draw time); and
  `Sided::by_channel` has no spelling, since the loader only writes
  `all` and the per-(channel, side) leaves.
- **Implementation surface** — the `theme-yaml` cargo feature:
  `serde_yaml` for parsing, a hand-written deserializer layer for the
  micro-grammars (color / length / margin / linetype strings), and a
  loader that resolves `extends` chains and the additive palette merge
  before producing a `Theme`. The default-theme serialization above is
  pinned by a round-trip fixture (`tests/fixtures/theme_default.yaml`
  must load to exactly `Theme::default()`); edit the two together.

## Considered and deferred (or rejected)

- **One-knob scaling (`base_size`).** Partially exists already: every
  built-in text size is `Rel`-chained to the root `text` element, and
  every linewidth to the root `line`, so setting `text.size` (and
  `line.width`) ripples through the whole theme. What does *not*
  follow are the absolute spacings (tick lengths, legend key sizes,
  margins) — those hang off `DEFAULT_*_PT` constants, not theme
  fields. A per-theme root length is an internal feature request
  first; the format would spell it `base_size: 11pt` with no other
  change. Deferred until then.
- **Additive relative sizes** (`+5pt` over the parent) — no internal
  representation (`Length` is `Abs | Rel`); `0.5x` covers the common
  case. Rejected for now.
- **CSS-declaration strings** (`labels: "family: X; color: blue"`) —
  a second parser inside the first, invisible to schema validation
  and GUI editors; YAML flow maps are already nearly as terse.
  Rejected.
- **Geom-default inheritance** (`ellipse` ← `polygon`, `bspline` ←
  `line`) — no such cascade exists in `GeomTheme`; fabricating it in
  the loader would make export unable to reproduce a file. Use YAML
  anchors for the repetition. Deferred to an internal change, if ever.
- **Miter limit** — `kurbo::Stroke` has one; `LineElement` doesn't
  carry it. Internal gap, not a format question; slots in as a field
  when added.
- **Left / right title placement for vertical scripts** — placement
  is anatomy-level (which slot the title occupies), not theme level.
  Out of scope until vertical-script layout exists.
- **`text_align_to` naming** — `edge` chosen over ggplot2's `plot`;
  the map to `AlignTo::Edge` is recorded above.
