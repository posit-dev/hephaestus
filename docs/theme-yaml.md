# Theme YAML format

A hand-authorable YAML format for specifying a `Theme` or `ThemePart`.
Status: **proposal** — no implementation yet.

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

### Three states for every element slot

Every slot holding an `Element<T>` has exactly three spellings:

| YAML | internal |
|---|---|
| key absent | `Element::Inherit` — no opinion, falls through |
| `slot: blank` | `Element::Blank` — hide, never falls through |
| `slot: { …map… }` | `Element::Set(T)` — per-field merge over the parent |

YAML `null` is an **error** everywhere. It reads as "unset," which
omission already says, and the one place a meaningful "no value" is
needed — `Option<ThemeColor>` *fields* like `RectElement::fill` — gets
an explicit word instead: `fill: none`. `none` is the
"transparent / not rendered" terminal value; an omitted `fill` is a
cascade hole. This mirrors the `Some(None)` vs `None` distinction the
Rust cascade relies on, without exposing YAML readers to it.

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

Grouping is applied only where the prefix is a real noun and the
mapping is one-to-one; everything else keeps the flat field name.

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

### Color

One string grammar covering every `ThemeColor` variant:

| YAML | internal |
|---|---|
| `#rgb`, `#rrggbb`, `#rrggbbaa` | `Fixed(Color)` |
| `paper`, `ink`, `accent` | the anchor variants |
| `named(panel)` | `Named("panel")` |
| `mix(a, b, 0.4)` | `Mix(a, b, t, Srgb)` — args are any color expression |
| `mix(oklab, a, b, 0.4)` | `Mix` in the named `ColorSpace` |
| `alpha(ink, 0.5)` | `Alpha(inner, 0.5)` |
| `none` | "no color" (only on `Option<ThemeColor>` fields) |

The anchor words are reserved only at the top of a color expression;
inside `palette.named` they are usable definition terms.

### Margin

CSS shorthand over `Length` entries: `5pt` (all sides),
`[v, h]`, `[top, h, bottom]`, `[top, right, bottom, left]`, or a map
`{ top: 5pt, left: 0 }` where omitted sides inherit. Entries may be
relative: `[0, 0, 0.5x, 0]`.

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
overrides for its four `[top, right, bottom, left]` arrays:

```yaml
panel:
  border:
    color: ink
    width: 1pt
    borders:                  # per-side overrides; array form
      bottom:                 # [top, right, bottom, left] also allowed
        width: 2pt
        style: double
```

A side that is absent from `borders` falls back to the scalar fields,
exactly like a `None` slot in the internal arrays — including the
re-anchoring rule (a layer that sets a scalar width re-anchors its
unset sides).

### Enums

Lowercase strings: `align: start | center | end`,
`valign: top | middle | bottom`, `angle: along | across | 45`
(degrees, bare number), `style: single | double`,
`cap: butt | round | square`, `join: miter | round | bevel`,
`text_align_to: panel | plot`,
`title_location` / `label_location: outside | inside`,
`direction: auto | horizontal | vertical`,
`fit: stretch | cover | contain`, `sampling: nearest | bilinear`.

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
`title_location`, `label_location`.

**`Alternating<T>`** (table rows / columns): `{ all, odd, even }`,
each a sparse layer merging per field.

**`legend_variants`**: a name → `LegendTheme` map; entries merge over
`plot.legend` per field, so a variant only states its differences.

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
        borders:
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
      fill: named(panel)
      width: 0
    border: blank
    grid:
      major:
        all: { color: named(grid), width: 0.5pt }
      minor:
        all: { color: named(grid), width: 0.25pt }

  axis:
    all:
      title:
        size: 11pt
        angle: along
        color: ink
      text:
        size: 0.8x
        color: named(tick_text)
      line: blank              # theme_gray has no axis baseline
      ticks: { color: named(tick), width: 1pt }
      ticks_minor: { color: named(tick), width: 1pt }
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
      frame: { fill: named(panel), width: 0 }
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
      all: { fill: named(strip), width: 0 }
    text:
      all:
        size: 0.8x
        color: named(strip_text)
        angle: along           # follows the panel edge
    padding: 5.5pt

  geom:
    point:
      size: 5pt
      shape: circle
      fill: none               # channel-or-nothing: no channel, no mark
      stroke: none
      stroke_width: 1pt
    line:    { stroke: none, width: 1pt, cap: butt, join: miter }
    segment: { stroke: none, width: 1pt, cap: butt, join: miter }
    bspline: { stroke: none, width: 1pt, cap: butt, join: miter }
    polygon: { fill: none, stroke: none, width: 1pt, cap: butt, join: miter }
    rect:    { fill: none, stroke: none, width: 1pt, cap: butt, join: miter }
    ellipse: { fill: none, stroke: none, width: 1pt, cap: butt, join: miter }
    wedge:   { fill: none, stroke: none, width: 1pt, cap: butt, join: miter }
    ribbon:  { fill: none, stroke: none, width: 1pt, cap: butt, join: miter }
    ribbon_bspline: { fill: none, stroke: none, width: 1pt, cap: butt, join: miter }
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
      text: { color: ink }
      padding: [3pt, 3.75pt]
    spanner:
      text: { color: ink, valign: bottom }
      background:
        borders:
          bottom: { width: 1.5pt, color: named(strip) }
    column_label:
      text: { color: ink, valign: bottom }
      padding: 3.75pt
    stub_head:
      text: { color: ink, valign: bottom }

  body:
    all:
      text: { color: ink, size: 0.8x, align: start }
      background: { fill: named(panel) }
    # odd / even omitted — no striping by default
  columns: {}                  # no per-column parity layers

  stub:
    text: { align: end }

  row_group:
    text: { size: 0.8x, color: named(strip_text), align: start }
    background: { fill: named(strip) }

  summary:
    text: { color: ink, align: start, font: { style: italic } }
    background: { fill: mix(named(panel), paper, 0.5) }   # grey96

  grand_summary: {}            # reads as a summary; boxed by its rule

  rules:
    all:
      # No outer box — an explicit zero width, not `blank`, so region
      # frames can still cascade through.
      frame: { width: 0 }
    header:  { frame: { width: 0 } }
    labels:  { frame: { width: 0 } }
    stub:
      vertical: { color: named(grid), width: 1.5pt }
      frame:
        borders:
          top:    { width: 0 }
          right:  { width: 1.5pt, color: named(grid) }
          left:   { width: 0 }
    body:
      horizontal: { color: named(grid), width: 0.75pt }
      vertical: { width: 0 }   # pinned off — an explicit Set
      frame: { width: 0 }      # no box around the body
    summary:
      horizontal: { width: 0 } # nothing between summary rows
      frame:
        borders:
          top:    { width: 1.5pt, color: named(grid) }
          bottom: { width: 1.5pt, color: named(grid) }
    grand_summary:
      horizontal: { width: 0 }
      frame:
        borders:
          top:    { width: 1.5pt, color: named(strip) }
          bottom: { width: 1.5pt, color: named(strip) }
    footer:
      frame: blank             # nothing may claim those edges
    row_group:
      horizontal: { color: named(grid), width: 1.5pt }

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
      background: named(panel)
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
or `Npt`.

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

- **`locale`** — a plain string (`de-DE`), held and passed through
  unparsed for now. Nothing consumes it yet; a structured form (map of
  `Locale` fields) can be added later without invalidating the string
  form, since the two are distinguishable by type.
- **Export (`Theme → YAML`).** A first-class need: the primary
  consumer is GUI theme editors that load a theme, let the user tweak
  it, and write it back out. Comments are not preserved — an export
  regenerates the file from the resolved values, in a canonical key
  order, with the default-theme serialization above as the layout
  reference. Two export shapes are worth supporting from the start:
  **full** (the whole resolved theme, no `extends` — self-contained,
  what a GUI wants for round-tripping) and **diff** (only the fields
  differing from a named base, emitted with `extends` — what a GUI
  writes when the user started from `bw` and moved two sliders). The
  diff shape is exactly the `ThemePart` the format deserializes into,
  so it falls out of the same code path.
- **Implementation surface** — likely a `theme-yaml` cargo feature:
  `serde_yaml` (or `serde_yml`) for parsing, a small hand-written
  deserializer layer for the micro-grammars (color / length / margin /
  linetype strings), and a loader that resolves `extends` chains and
  the additive palette merge before producing a `ThemePart`.
