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

Every file deserializes into a sparse `ThemePart` — what the file
states, nothing more. What loading *returns* depends on the
document's own keys, because a part is useful two ways:

- It is a **complete theme** (`Theme`) when a base exists to merge
  it over: `complete: true` supplies the null theme as that base, and
  `extends` supplies a built-in variant, a registry theme or another
  theme file.
- It is a **theme part** (`ThemePart`) otherwise: a sparse override
  the caller merges onto a theme themselves — per plot through
  `Plot::theme_override`, per composition through
  `PlotComposition::set_theme_override_at`, or onto an explicit
  `Theme` with `Theme::merge`. The motivating shape is a tweak that
  must not fork the theme tree: a part that removes the vertical
  grid lines, applied to the one bar plot in a composition.

The kind rules, precisely:

| document declares | loads as |
| --- | --- |
| `complete: true` | `Theme` — part merged over `Theme::null()` |
| `complete: true`, `extends` a theme | `Theme` — part merged over it |
| `extends` a built-in variant or a theme file | `Theme` — part merged over it |
| `extends` a part file | `ThemePart` — composed part-over-part |
| none of the above (optionally `complete: false`) | `ThemePart` |

`complete: true` against a *part* base is a load error (there is no
theme to seal), as is `complete: false` against a *theme* base (the
document is complete by construction — drop the key). Loading merges
a theme-producing document whole and then validates it: every named
color reference must resolve against the merged palette, and the
palette must hold no reference cycle. A part skips that validation —
a name it doesn't define may be defined where it lands; unknown at
draw time, a name resolves to ink.

`extends` references:

- `extends: <name>` — a built-in variant (`default`, `dark`,
  `minimal`, `classic`, `bw`, `void`); always a theme.
- `extends: "@name"` — a document from the **host registry**:
  `load_theme_with_resolver` takes a resolver mapping the name to
  source text. The `@` sigil keeps the host namespace apart from
  built-ins and paths, so a document reads standalone. A registry
  document may itself extend a built-in, a path (resolved against the
  extending document's directory) or another `@name`; cycles through
  names are a load error, and the kind of the registered document
  (theme or part) propagates to the extender per the table. This is
  how an application (a GUI theme editor, a brand theme suite) gives
  its themes stable names without the format owning a search path.
- `extends: <path>` — another theme file (relative to the extending
  file), resolved recursively. Cycles are a load error.

The loader projects one way each: `load_theme` returns a `Theme` and
errors on a part document, `load_theme_part` returns a `ThemePart`
and errors on a theme document — each message points at the other
loader. (`load_theme_file` / `load_theme_part_file` and the
`_with_meta` / `_with_resolver` variants mirror them.)

A part merges at the granularity the file expresses: element slots
per field, containers (`panel.grid`, `axis`, `strip`) per slot, geom
and legend defaults per field, the palette per entry, margins per
side. Blanking the `y` grid channel really does leave the `x`
channel and the shared `all` hairline alone.

### Declaring completeness: `complete: true`

The merge over the base is what makes sparse files convenient — and
what couples them to it: any value a file leaves unset is taken from
`Theme::default()`, so the file's rendering drifts if the built-in
default ever changes. A document that wants no such coupling declares
it with one top-level key:

```yaml
complete: true
```

With the flag set, the file merges over the **null theme**
(`Theme::null()`) instead of `Theme::default()`. The null theme is
the empty theme: every slot `Inherit`, every root-element field
unset, margins / paddings / gaps zeroed, geom and legend defaults
unset, and a grayscale palette (white paper, black ink, neutral gray
accent) with no named colors. Omission therefore genuinely means
"no opinion" — an unmentioned slot is `Inherit` and cascades to the
file's own root elements, and an unmentioned numeric field reads its
documented format constant at draw time: the element types'
`*_concrete_defaults()` safety nets, the geom `DEFAULT_*` constants
(`DEFAULT_POINT_SIZE_PT`, `DEFAULT_LINEWIDTH_PT`, …), and the legend
`DEFAULT_KEY_SIZE` / `DEFAULT_BAR_*` constants. The rendered output
depends only on the file and those constants — never on a built-in
variant's current settings, so the theme is sealed against drift when
the defaults evolve. `complete: true` on its own consults no base — the file seals
itself against the null theme. It *may* still `extends` a theme
(a built-in, a registry theme or a theme file), in which case the
file's part merges over that theme; what it may not extend is
another part, since a part is no base.

Two consequences worth internalizing:

- **A minimal complete file is valid and useful.** Roots plus a
  palette is a real theme: chrome inherits the roots, points render
  at the format's 5pt default, legend key cells at 1.2 × the root
  text lineheight. What you don't say, the constants say.
- **What the constants say is fixed, not styled.** A complete file
  that wants ggplot2's look must set the panel fill, the key swatch
  size and so on itself — nothing answers "what would
  `Theme::default()` do here" anymore. The exporter emits every
  field explicitly, so an `export_theme` document round-trips over
  the null base unchanged and is the practical starting point for a
  hand-tuned complete theme.

A related spelling note: the numeric geom / legend fields are the
ones whose "no opinion" is a *constant* rather than an inheritance —
and since a complete file has no base to clear, `field: null` on them
simply means the same as omission (unset → constant). Against a
built-in base the same spelling actively resets the field back to the
constant, which is how a diff export expresses it.

### Format version

A document may declare the format it is written against with one
top-level key:

```yaml
api_version: hep/v1
```

The key is **optional to write, enforced when present**: the loader
validates it before anything else (a newer format may give even
`extends` different semantics) and rejects a different major, a
newer minor, or a malformed value with
`unsupported api_version "…" — this build reads "hep/v1"` — see the
comparison rule under Versioning policy below. That
enforcement is the point of having the key at all — because unknown
*keys* are load errors in this format, any additive change later is
breaking for older loaders, and the header is what turns that
breakage into a clear, actionable message instead of a confusing
one. The exporter always emits it; `plot::theme::API_VERSION` holds
the value the build reads. (`hep/v1` is the *format's* version —
unrelated to the crate version, and to the inert `version:` metadata
key, which is the theme's own.)

### Versioning policy

The version string is `hep/vMAJOR` or `hep/vMAJOR.MINOR`. The two
components make different promises:

- **Major** (`hep/v1` → `hep/v2`) — a change that alters what an
  existing document *means*: removing or renaming a key, narrowing a
  value grammar, changing cascade or merge semantics, changing what
  `blank` / `inherit` / `none` do, or changing resolution such that a
  v1 file loads to a different `Theme`. A loader rejects any major it
  does not know, full stop.
- **Minor** (`hep/v1` → `hep/v1.1`) — a purely additive change: a new
  optional key, a new enum word, a new color-grammar function, a new
  section, a new metadata key. Also a *relaxation*: accepting input
  the format previously rejected (as when `slot: inherit` was added).
  Every document valid at 1.x is valid with identical meaning at
  1.(x+1). (The `slot: inherit` spelling and `field: null` resets were
  both such relaxations — input earlier builds rejected.)

The loader contract follows:

- **New loader, old file — guaranteed.** A loader that knows 1.y
  reads every `hep/v1.x` file with x ≤ y identically to a 1.x loader.
  Within a major version, old files never need migrating; a major
  bump is the only thing that can invalidate one.
- **Old loader, new file — not guaranteed, but explicit.** This
  format errors on unknown keys by design (that is what catches
  typos), so a 1.0 loader cannot promise to read a 1.1 file that uses
  1.1's additions. What it *must* do is reject an `api_version` newer
  than it knows up front, with the unsupported-version message —
  never a cascade of unknown-key errors that hide the real cause.
  Permissive reading of newer-minor files is deliberately *not* the
  contract: silently dropping a user's keys is worse than refusing
  the file.
- **Comparison.** A loader parses `hep/vMAJOR[.MINOR]` and rejects a
  document whose major differs from its own, or whose minor exceeds
  its own. The current build knows exactly `hep/v1`, so it rejects
  `hep/v1.1` (newer minor), `hep/v2` (newer major) and anything not
  of this shape.
- **The crate's release cycle is independent.** `api_version` changes
  only when the format changes — a hephaestus release may add
  features without touching it, and a `hep/v2` need not coincide with
  a crate major version.
- **The exporter** always emits the newest version it knows how to
  write (today: `hep/v1`). If a future format version coexists with
  readers that only know an older one, the exporter is where a
  `--format-version` downgrade would live.

One corner worth stating: a `ThemeRegistry` folder may mix format
versions — registration indexes metadata only, and each theme is
validated against `api_version` when a document actually loads it,
so a too-new file in the folder breaks only the themes that extend
it, with the same up-front error.

### Document metadata

A document may name itself with three **inert** keys at the top
level — parsed and returned to the caller (`load_theme_with_meta` /
`load_theme_file_with_meta` yield them beside the `Theme`), never
consulted during loading:

```yaml
name: Corporate dark
description: Brand theme for slide decks
version: 1.2
```

Nothing resolves against them (`extends` looks at names a host
registers, not at what a file calls itself), and the exporter does
not emit them, since a `Theme` does not carry them. They exist so a
theme picker can show a display name without reading the filename.

### The folder registry

The standard host registry is `ThemeRegistry`: a directory of drop-in
theme files, indexed by the `name:` each file gives itself — the
filename is freeform. `ThemeRegistry::load_dir` scans one level of
`*.yaml` / `*.yml` and builds the name → theme index; a file without
a `name:` is not registered (it stays extendable by path).
Registration rejects names that would be unreachable — a duplicate, a
built-in variant's name, a leading `@` — naming the offending files.

```rust
let registry = ThemeRegistry::load_dir("~/.config/myapp/themes")?;
registry.entries()                 // (name, metadata) pairs, sorted — a theme picker
registry.load("corporate dark")    // LoadedTheme::Theme or ::Part — the document's own kind
registry.load_theme("corporate")   // …typed: errors if the document is a part
registry.load_part("tweaks")       // …and vice versa
registry.resolver()                // plug into load_theme_with_resolver,
                                   // so user documents can extends: "@name"
```

A registry theme's own `extends` resolves against the registry folder
for paths and against the registry for `@name`s, so chained themes
live side by side. The registry is a snapshot; rescan to pick up
files dropped in later. It is a native-only API (`std::fs`) — a wasm
host builds the same index from fetched sources through
`load_theme_with_resolver` directly.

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

### Clearing a field the base sets: `field: null`

Omission, `blank` and `inherit` cover the slot level. One level down,
inside a `Set` map, every field the base may set has the analogous
tri-state:

| YAML | effect |
|---|---|
| key absent | no opinion — the base's field cascades through |
| `field: null` | **reset** — clear the field to `None`, dropping the base's value |
| `field: <value>` | set — override the base's field |

A reset field resolves onward at draw time exactly as an unset one
does — through the parent elements to the concrete defaults — so
`title: { size: null }` reads "the title has no size opinion of its
own," which is a different struct from the base's pinned size, not a
hidden title. On color fields the reset has a dedicated word:
`fill: none` (the "transparent / not rendered" terminal value);
`null` is accepted as a synonym so the rule "null clears" is uniform.
This mirrors the `Some(None)` vs `None` distinction the Rust cascade
relies on, without exposing YAML readers to it — and it is what lets
built-ins like `classic()` (unpinned table text colors) and `void()`
(cleared axis fields) round-trip through an export exactly.

Resets apply everywhere a sparse `Option` field parses: the element
fields (`size`, `color`, `font.weight`, …), the typed axis fields
(`tick_length`, `title_location`, …), table cell `padding`, the
geom-default colors, and the geom / legend numeric fields whose unset
state is a format constant rather than an inheritance (`size`,
`width`, `anchor_x`, `opacity`, the legend `key` / `bar` dimensions,
…). For those a reset reads "no opinion — read the draw-time
constant," which is also what a diff export emits for them. Three spots merge rather than replace on load
and so take no reset: a `RectElement`'s per-side border arrays (a set
array replaces wholesale and round-trips; clearing the whole array has
no spelling), a `FontSpec`'s `features` / `variations` lists (per-tag
merge; removing a base's tag has no spelling), and rich-text selector
fields (the exporter falls back to `base: empty` when a diff is
inexpressible there). Elsewhere `null` remains an **error** — on
slots, margins, and plain scalars it reads as "unset," which omission
already says.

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

The palette merges granularly — a file that extends `minimal` and
adds one brand color must not wipe the base's `named` ramp:

- `paper` / `ink` / `accent` merge individually — the child overrides
  only the anchors it names.
- `named` merges per entry — new names are added; an existing name
  replaces just that definition. Other base entries survive.
- Override entries resolve against the **merged** palette:
  `panel: mix(paper, ink, 0.15)` reads the child's merged anchors, and
  entries referencing `panel` (e.g. the default summary fill) pick up
  the new level — the same semantics as `Palette::set_named`.
- A **self-reference reads the definition in place where the part
  lands**: `panel: mix(panel, ink, 0.15)` darkens the *inherited*
  `panel`. The substitution is deferred to application, so a theme
  part spelling it re-levels whatever palette it is merged onto —
  `Theme::default()` and `bw()` give it different values, each
  correct for that target. A theme document that self-references a
  name with no inherited definition is a load **error**; mutual
  references between entries are cycles and are load errors (the
  format fails fast where the runtime would fall back to `ink`).
- `named: { panel: none }` removes an entry where the part lands. In
  a *theme* document a removal whose name is still referenced is a
  load error — the produced theme must be self-consistent; in a part
  it is fine, and references resolve to `ink` at draw time.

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
| `0.5 * text.size` | `Length::Anchored(TextSize, 0.5)` |
| `{ abs: 11 }`, `{ rel: 1.2 }` | explicit fallback forms |

Bare numbers are pt, not multipliers — pt is the safer misreading, and
relatives must say so. `x` reads as "times the parent."

Simple arithmetic is allowed and constant-folds at parse time:
`0.5 * 11pt`, `2 * 5.5pt`, `(4pt + 1pt) / 2`. The grammar is literals,
`+ - * /` and parentheses over one optional unit suffix. This exists
for hand editing ("half of what it was") without head-math; it is not
a variable system. (Additive *relative* sizes like "+5pt over the
parent" have no internal representation and are out of scope.)

### Root anchors

Three dotted identifiers stand for the resolved values of the theme's
root elements, and participate in the same arithmetic — scaled or
divided by constants, never folded to a number:

| atom | value |
|---|---|
| `text.size` | the root text element's resolved size |
| `text.lineheight` | the root text element's resolved lineheight |
| `line.width` | the root line element's resolved width |

```yaml
title:
  margin: [0, 0, 0.5 * text.size, 0]     # the half_line idiom
axis:
  all:
    tick_length: 2.5 * line.width
    tick_gap: text.size / 4
```

An anchored length is **symbolic**: it parses to
`Length::Anchored(anchor, factor)` and resolves at draw time against
the *effective* theme's root, the way a palette reference resolves
against the effective palette. Three consequences:

- An `extends` child that overrides `text.size` re-anchors the base's
  referenced lengths — the property CSS `rem` has and a baked
  constant could not give.
- A per-plot `ThemePart` overriding a root element carries anchored
  lengths along, since resolution reads the per-plot merged theme.
- An anchor referenced *inside its own root element*
  (`text: { size: 1.2 * text.size }`) reads the concrete default, so
  an anchor never depends on itself — the counterpart of the palette
  self-reference rule.

Anchors scale and divide only: `text.size * 2`, `text.size / 4` and
parenthesized forms are valid; adding an anchor to a plain length
(`text.size + 2pt`), multiplying two anchors, dividing *by* an
anchor, or combining one with `x` are load errors. Where no theme is
in scope — the rich-text shaping path, which has its own `em` / `rem`
units — an anchored length falls back to the concrete defaults
(11pt text, 1pt line).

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
| `none` | "no color" — the reset spelling on `Option<ThemeColor>` fields (`null` is a synonym) |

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
  weight: 600                # 1..=1000, or names: thin … regular, bold, black
  width: 87.5                # percentage, or names: condensed, expanded, …
  style: italic              # normal | italic | oblique, or { oblique: 10deg } —
                             # the angle takes the same suffixes as `angle` (below)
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
expanded in `[top, right, bottom, left]` order (a bare list of
numbers under `linetype` is one shared dash pattern, not a per-side
list; a shorthand beside a per-side entry for the same field is a
load error, as are both `x` and `theta` — or `y` and `radius` — in
one container):

```yaml
panel:
  border:
    sides:
      width: [0, 1pt]         # top/bottom 0, left/right 1pt
```

A side set to `blank` draws no border there — sugar for `width: 0`:

```yaml
panel:
  border:
    sides:
      bottom: blank           # every side but the bottom
```

The shorthand list also works one level up, directly on the element's
`color`, `width` and `style` — `border: { color: [blue, red] }` is
`sides: { color: [blue, red] }` spelled shorter. `linetype` is the
exception at that level: a sequence there is already an inline dash
pattern (`linetype: [4pt, 2pt]`), so per-side linetype lists live
under `sides:` only.

A side that is absent from `sides` falls back to the scalar fields,
exactly like a `None` slot in the internal arrays — including the
re-anchoring rule (a layer that sets a scalar width re-anchors its
unset sides).

### Enums

Lowercase strings: `align: start | center | end`,
`valign: top | middle | bottom`, `style: single | double`,
`cap: butt | round | square`, `join: miter | round | bevel`,
`text_align_to: panel | edge`,
`title_location` / `label_location: outside | inside`,
`direction: auto | horizontal | vertical`,
`fit: stretch | cover | contain`, `sampling: nearest | bilinear`.

`plot.legend.direction` picks which way keys / the bar flow within a
legend: `auto` (the default) derives it from the placement side —
horizontal for top / bottom legends, vertical for left / right and
in-panel ones — and a concrete value overrides that implication, so a
`bottom` legend can stack its keys in a column or a `right` legend
lay them out in a row.

`text_align_to` maps `panel` → `AlignTo::Panel` (align to the panel
column) and `edge` → `AlignTo::Edge` (align to the figure edge, i.e.
the full plot interior). `angle: along | across` needs no context from
the author: the chrome renderer supplies the surface's baseline
direction at draw time (0° / 90° on straight axis sides, the arc
tangent on polar baselines). A fixed angle is a bare number of degrees
or a string with a `deg`, `rad` or `pi` suffix — `45`, `45deg`,
`0.5rad`, `1.5pi` (= 270°); the font style's `{ oblique: … }` takes
the same spellings.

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
`plot.legend` per field, so a variant only states its differences. A
variant set to `none` removes it where the part lands — the one
spelling a diff export needs for "the base registered this and the
theme doesn't".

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

This is `Theme::default()` written in the format — a complete
document, sealed with `complete: true`, that fully populates the
part. It doubles as the reference for every key the format accepts,
and it is byte-identical to `export_theme(&Theme::default())` and to
`tests/fixtures/theme_default.yaml` below the fixture's header
comment — whose load must reproduce the theme exactly.

```yaml
api_version: hep/v1
complete: true
palette:
  paper: "#ffffff"
  ink: "#000000"
  accent: "#3373d9"
  named:
    grid: mix(paper, ink, 0)
    panel: mix(paper, ink, 0.08)
    strip: mix(paper, ink, 0.15)
    strip_text: mix(paper, ink, 0.9)
    tick: mix(paper, ink, 0.8)
    tick_text: mix(paper, ink, 0.7)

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
  text_linewidth: 1pt
  markdown: false
line:
  color: ink
  width: 1pt
  linetype: solid
  style: single
  cap: butt
  join: miter
rect:
  linetype: solid
  style: single
  corner_radius: 0

title:
  font:
    weight: bold
  size: 1.2x
  align: start
  valign: top
  margin: [0, 0, 5.5pt]
subtitle:
  align: start
  valign: top
  margin: [0, 0, 5.5pt]
caption:
  size: 0.8x
  align: end
  valign: top
  margin: [5.5pt, 0, 0]
text_align_to: panel
background:
  fill: paper
  width: 0
margin: 0
padding: 5.5pt

rich_text:
  base: default
  selectors: {}

plot:
  panel:
    background:
      fill: panel
      width: 0
    border: blank
    grid:
      major:
        all:
          color: grid
          width: 0.5pt
      minor:
        all:
          color: grid
          width: 0.25pt
  axis:
    all:
      title:
        color: ink
        size: 11pt
        angle: along
      text:
        color: tick_text
        size: 0.8x
      line: blank
      ticks:
        color: tick
        width: 1pt
        linetype: solid
        style: single
        cap: butt
        join: miter
      ticks_minor:
        color: tick
        width: 1pt
        linetype: solid
        style: single
        cap: butt
        join: miter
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
    axis:
      line: blank
      ticks: blank
      ticks_minor: blank
    key:
      frame:
        fill: panel
        width: 0
      width: 1.2 * text.lineheight
      height: 1.2 * text.lineheight
      spacing: 4pt
    bar:
      length: 100pt
      width: 1.2 * text.lineheight
      frame: {}
    spacing: 10pt
    gap: 10pt
  strip:
    background:
      all:
        fill: strip
        width: 0
    text:
      all:
        color: strip_text
        size: 0.8x
        angle: along
    padding: 5.5pt
  geom:
    point:
      size: 5pt
      shape: circle
      fill: ink
      stroke: none
      stroke_width: 1pt
    line:
      stroke: ink
      width: 1pt
      cap: butt
      join: miter
    segment:
      stroke: ink
      width: 1pt
      cap: butt
      join: miter
    bspline:
      stroke: ink
      width: 1pt
      cap: butt
      join: miter
    polygon:
      fill: ink
      stroke: none
      width: 1pt
      cap: butt
      join: miter
    rect:
      fill: ink
      stroke: none
      width: 1pt
      cap: butt
      join: miter
    ellipse:
      fill: ink
      stroke: none
      width: 1pt
      cap: butt
      join: miter
    wedge:
      fill: ink
      stroke: none
      width: 1pt
      cap: butt
      join: miter
    ribbon:
      fill: ink
      stroke: none
      width: 1pt
      cap: butt
      join: miter
    ribbon_bspline:
      fill: ink
      stroke: none
      width: 1pt
      cap: butt
      join: miter
    text:
      size: 12pt
      anchor_x: 0.5
      anchor_y: 0.5
      weight: regular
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
      size: 12pt
      anchor_x: 0
      anchor_y: 0.5
      weight: regular
      fill: ink
      tracking: 0
      underline: false
      strikethrough: false
      text_stroke: none
      text_linewidth: 1pt
      markdown: false
    text_fit:
      min_font: 6pt
      max_font: 96pt
      weight: regular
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
    image:
      anchor_x: 0.5
      anchor_y: 0.5
      fit: stretch
      sampling: bilinear
      opacity: 1
    marker_outline: 0.5pt

table:
  footnote:
    color: ink
    size: 0.9x
    align: start
    margin: 0
  heading:
    all:
      text:
        color: ink
      padding: [3pt, 3.75pt]
    spanner:
      text:
        valign: bottom
      background:
        color: strip
        width: 0
        sides:
          bottom:
            width: 1.5pt
    column_label:
      text:
        valign: bottom
      padding: 3.75pt
    stub_head:
      text:
        valign: bottom
  body:
    all:
      text:
        color: ink
        size: 0.8x
        align: start
      background:
        fill: panel
    odd: {}
    even: {}
  columns:
    all: {}
    odd: {}
    even: {}
  stub:
    text:
      align: end
  row_group:
    text:
      color: strip_text
      size: 0.8x
      align: start
    background:
      fill: strip
  summary:
    text:
      font:
        style: italic
      color: ink
      align: start
    background:
      fill: mix(panel, paper, 0.5)
  grand_summary: {}
  rules:
    all:
      frame:
        width: 0
    header:
      frame:
        color: grid
        width: 0
        sides:
          width: 0
    labels:
      frame:
        color: grid
        width: 0
        sides:
          width: 0
    stub:
      vertical:
        color: grid
        width: 1.5pt
      frame:
        sides:
          top:
            width: 0
          right:
            width: 1.5pt
            color: grid
          left:
            width: 0
    body:
      horizontal:
        color: grid
        width: 0.75pt
      vertical:
        width: 0
      frame:
        color: grid
        width: 0
        sides:
          width: 0
    summary:
      horizontal:
        width: 0
      frame:
        sides:
          top:
            width: 1.5pt
            color: grid
          bottom:
            width: 1.5pt
            color: grid
    grand_summary:
      horizontal:
        width: 0
      frame:
        sides:
          top:
            width: 1.5pt
            color: strip
          bottom:
            width: 1.5pt
            color: strip
    footer:
      frame: blank
    row_group:
      horizontal:
        color: grid
        width: 1.5pt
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
  base: inherit                # or `default` / `empty` — see below
  selectors:
    strong: { weight: 800 }
    code:
      background: panel
    .warning:                  # `{.warning …}` spans and `:::warning` divs
      color: "#b91c1c"
      background: mix(paper, "#b91c1c", 0.06)
      padding: [0.25em, 0.5em]
    "#name": { color: accent }   # `{#name …}` ids share the map verbatim — quote the key: unquoted, `#` starts a comment
```

### Base sheet

`base: inherit` (the default when `base` is omitted) overlays the
sheet in place where the document's part lands — the theme's current
sheet for a theme document, the application target's for a theme part.
`base: default` starts from `RichTextStyleSheet::new()` — the
marquee-parity sheet — regardless of what is in place, and
`base: empty` starts from `RichTextStyleSheet::empty()`, for full
manual control. Each selector entry **overlays** the matching delta
per field, exactly like `StyleDelta::overlay`: fields the entry sets
win, fields it omits keep the base sheet's value. A selector the base
doesn't define is added; an entry of `none` removes one the base
defines (`selectors: { h1: none }`).

This mirrors the palette rule: a theme file that tweaks `strong` must
not wipe the heading ramp. One part-file caveat: a selector's
`margin` / `padding` / `border_width` shorthand is wholesale per
entry — a partial shorthand fills its omitted sides with zero, since
the base entry it would read them from isn't known until the part is
applied.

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
- **Parsing is base-less; merging is what parts do.** Every document
  parses into a sparse `ThemePart` — the same type `Plot::theme_override`
  carries — and only then does the kind rule merge it over a base (or
  hand it back as a part). Part application merges at the file's own
  granularity: element slots per field, containers per slot, geom /
  legend / axis defaults per field, the palette per entry, margins
  per side. Subtree `blank` expands to the most-specific cascade
  layers, which is what lets a deeper `Set` read as an exemption
  (`axis: { blank: true, x: { bottom: { title: … } } }`) — the
  internal per-field cascade would let a `Blank` at a parent layer
  veto it otherwise.
- **`serde_yaml` is deprecated upstream.** The prototype uses it
  (0.9) because it is the battle-tested option and compiles on the
  crate's MSRV; swapping the parser crate later touches only
  `value.rs` — the micro-grammars are hand-written and crate-agnostic.

- **`locale`** — a plain string (`de-DE`), held and passed through
  unparsed for now. Nothing consumes it yet; a structured form (map of
  `Locale` fields) can be added later without invalidating the string
  form, since the two are distinguishable by type.
- **Export (`Theme → YAML`).** Implemented as `export_theme` (full:
  the whole resolved theme, sealed with `complete: true` —
  self-contained, what a GUI theme editor wants for round-tripping),
  `export_theme_diff` (only the fields differing from a named base,
  emitted with `extends` — what a GUI writes when the user started
  from `bw` and moved two sliders), and `export_theme_part` (a sparse
  part document — target-relative states like `inherit` spellings,
  field clears and legend-variant removals do not survive it).
  Emission is canonical key order with the
  default-theme serialization above as the layout reference; comments
  are not preserved. Cleared fields spell `null` (`none` on colors),
  so every built-in variant — `classic()`'s unpinned table colors and
  `void()`'s cleared axis fields included — round-trips exactly. The
  remaining losses are inherent to the format: concrete colors emit as
  8-bit hex and quantize on re-load; the three merge-not-replace spots
  listed under "Clearing a field the base sets" (border arrays,
  feature / variation lists, rich-text selector fields); and
  `Sided::by_channel` has no spelling, since the loader only writes
  `all` and the per-(channel, side) leaves.
- **Implementation surface** — the `theme-yaml` cargo feature:
  `serde_yaml` for parsing, a hand-written deserializer layer for the
  micro-grammars (color / length / margin / linetype strings), and a
  loader that resolves `extends` chains, parses sections into a
  `ThemePart`, and applies the kind rule. The default-theme
  serialization above is pinned by a round-trip fixture
  (`tests/fixtures/theme_default.yaml` must load to exactly
  `Theme::default()`); edit the two together.

## Considered and deferred (or rejected)

- **One-knob scaling (`base_size`).** Partially exists already: every
  built-in text size is `Rel`-chained to the root `text` element, and
  every linewidth cascades to the root `line` (relative widths read
  against the root width), so setting `text.size` (and `line.width`)
  ripples through the whole theme. Legend key and bar sizes follow
  too — they default to `1.2 * text.lineheight`. What does *not*
  follow are the absolute spacings (tick lengths, paddings, margins)
  — those hang off `DEFAULT_*_PT` constants, not theme fields. A
  per-theme root length is an internal feature request first; the
  format would spell it `base_size: 11pt` with no other change.
  Deferred until then.
- **Additive relative sizes** (`+5pt` over the parent) — no internal
  representation (`Length` is `Abs | Rel | Anchored`); `0.5x` covers
  the common case. Rejected for now.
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
