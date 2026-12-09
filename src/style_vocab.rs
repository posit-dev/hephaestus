//! Shared styling vocabulary — the small value types that both the
//! plot theme and the text layer express visual quantities in.
//!
//! Three groups live here:
//!
//! - **[`Length`] / [`Margin`]** — a measurement that's an absolute
//!   pt value, a multiplier against a parent's resolved length, or a
//!   multiplier against a root element's resolved value (a
//!   [`LengthAnchor`]), plus the four-sided container over it. Mirrors
//!   ggplot2's `rel()` affordance: a sub-element's `size_pt` can be
//!   `Rel(1.5)` to read as "1.5× the inherited parent size" without
//!   recomputing absolute values. Resolution is one step —
//!   `length.resolve(parent_pt, anchors)`; walking the inheritance
//!   chain is the caller's job, and [`LengthAnchors::DEFAULT`] stands
//!   in where no theme is in scope.
//! - **[`Palette`] / [`ThemeColor`]** — three semantic colour anchors
//!   (`paper` / `ink` / `accent`) and references into them. Swapping
//!   `paper` ↔ `ink` inverts every element that references them,
//!   which is how a dark theme is a one-line `invert()`.
//!   `ThemeColor::Fixed(...)` remains available for the rare case
//!   where a colour should be locked regardless of palette.
//! - **[`HAlign`] / [`VAlign`]** — alignment within a slot.
//!
//! These sit at the crate root rather than under `plot::theme` because
//! `text::rich` resolves palette colours and relative sizes while
//! shaping, and the low-level text layer must not depend on the
//! high-level plot layer. `plot::theme` re-exports every item here, so
//! plot-side code can address them through the theme.

use crate::color::{lerp_color, rgb, Color, ColorSpace};

// `LinetypeStep` lives in `zygos` so a scale can carry a column of dash
// patterns; re-exported here because it is style vocabulary like `Color`
// and because `crate::linetype`'s constructors enforce the
// dash/marker–gap alternation it describes. Step lengths are multiples
// of the stroked line's width — see [`crate::linetype`].
pub use zygos::LinetypeStep;

// ─── Length ─────────────────────────────────────────────────────────────────

/// Default text size, pt. Single source of truth shared by the text
/// concrete defaults (which wrap it in `Length::Abs`) and any chrome
/// site that needs the bottom-of-cascade parent value to resolve a
/// `Length::Rel`. Matches ggplot2's `base_size = 11`.
pub const DEFAULT_TEXT_SIZE_PT: f64 = 11.0;
/// Default text lineheight multiplier — applied as `Rel(_)` against
/// the resolved text size.
pub const DEFAULT_TEXT_LINEHEIGHT: f64 = 1.2;
/// Default line width, pt. Shared by the line concrete defaults and
/// any chrome site that needs the bottom-of-cascade parent value to
/// resolve a `Length::Rel`.
pub const DEFAULT_LINEWIDTH_PT: f64 = 1.0;

/// A root-element value an anchored [`Length`] resolves against.
/// Anchors give a measurement a fixed, nameable reference frame that
/// does not depend on which slot consumes it — the way CSS `rem`
/// reads the root font size regardless of nesting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LengthAnchor {
    /// The root text element's resolved size.
    TextSize,
    /// The root text element's resolved lineheight.
    TextLineheight,
    /// The root line element's resolved width.
    LineWidth,
}

impl LengthAnchor {
    /// The value this anchor takes with no theme in scope: the
    /// concrete bottom-of-cascade defaults.
    pub fn default_pt(self) -> f64 {
        match self {
            Self::TextSize => DEFAULT_TEXT_SIZE_PT,
            Self::TextLineheight => DEFAULT_TEXT_SIZE_PT * DEFAULT_TEXT_LINEHEIGHT,
            Self::LineWidth => DEFAULT_LINEWIDTH_PT,
        }
    }
}

/// The resolved root-element values that anchored [`Length`]s read.
/// Carried by value so resolution stays a pure function of the length
/// and its context.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LengthAnchors {
    /// Root text size, pt.
    pub text_size_pt: f64,
    /// Root text lineheight, pt.
    pub text_lineheight_pt: f64,
    /// Root linewidth, pt.
    pub line_width_pt: f64,
}

impl LengthAnchors {
    /// The concrete bottom-of-cascade values — what anchored lengths
    /// resolve against where no theme is in scope (the rich-text
    /// shaping path), and what an anchor referenced *inside* its own
    /// root element reads, so an anchor never depends on itself.
    pub const DEFAULT: Self = Self {
        text_size_pt: DEFAULT_TEXT_SIZE_PT,
        text_lineheight_pt: DEFAULT_TEXT_SIZE_PT * DEFAULT_TEXT_LINEHEIGHT,
        line_width_pt: DEFAULT_LINEWIDTH_PT,
    };

    /// The resolved value of one anchor.
    #[inline]
    pub fn get(&self, anchor: LengthAnchor) -> f64 {
        match anchor {
            LengthAnchor::TextSize => self.text_size_pt,
            LengthAnchor::TextLineheight => self.text_lineheight_pt,
            LengthAnchor::LineWidth => self.line_width_pt,
        }
    }
}

impl Default for LengthAnchors {
    /// [`Self::DEFAULT`] — the concrete bottom-of-cascade values.
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// A measurement: absolute, relative to a parent, or anchored to a
/// root element's resolved value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Length {
    /// Absolute size in pt.
    Abs(f64),
    /// Multiplier against the inherited parent's resolved length.
    /// `Rel(1.5)` on a child = 1.5× the parent's resolved pt value.
    Rel(f64),
    /// Multiplier against a root element's resolved value, read from
    /// the [`LengthAnchors`] in scope rather than from the parent —
    /// `Anchored(TextSize, 0.5)` is half the root text size wherever
    /// the length sits.
    Anchored(LengthAnchor, f64),
}

impl Length {
    /// Resolve against the parent's already-resolved pt value and the
    /// anchors in scope. `Abs` ignores both; `Rel(m)` returns
    /// `parent_pt * m`; `Anchored(a, m)` returns `anchors.get(a) * m`.
    #[inline]
    pub fn resolve(self, parent_pt: f64, anchors: LengthAnchors) -> f64 {
        match self {
            Length::Abs(v) => v,
            Length::Rel(m) => parent_pt * m,
            Length::Anchored(a, m) => anchors.get(a) * m,
        }
    }

    /// `true` if this is an absolute length.
    #[inline]
    pub fn is_abs(self) -> bool {
        matches!(self, Length::Abs(_))
    }
}

/// Ergonomic constructor: `pt(11.0)` reads as a concrete 11 pt size.
#[inline]
pub const fn pt(v: f64) -> Length {
    Length::Abs(v)
}

/// Ergonomic constructor: `rel(1.5)` reads as "1.5× the inherited
/// parent size".
#[inline]
pub const fn rel(v: f64) -> Length {
    Length::Rel(v)
}

impl Default for Length {
    /// `Rel(1.0)` — "same as the parent's resolved length". A safe
    /// default for sub-element fields that should inherit by default.
    fn default() -> Self {
        Length::Rel(1.0)
    }
}

/// Four-sided spacing in pt, with each side an independent
/// [`Length`]. Resolves against an outer parent measurement (typically
/// the element's `size_pt` for text margins, or a fixed pt for
/// container padding).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Margin {
    /// Top edge length.
    pub top: Length,
    /// Right edge length.
    pub right: Length,
    /// Bottom edge length.
    pub bottom: Length,
    /// Left edge length.
    pub left: Length,
}

impl Margin {
    /// Construct a margin with all four sides set to `v`.
    #[inline]
    pub const fn all(v: Length) -> Self {
        Self {
            top: v,
            right: v,
            bottom: v,
            left: v,
        }
    }

    /// Construct a margin with explicit per-side values.
    #[inline]
    pub const fn new(top: Length, right: Length, bottom: Length, left: Length) -> Self {
        Self {
            top,
            right,
            bottom,
            left,
        }
    }

    /// Resolve every side against `parent_pt` and the anchors in
    /// scope, returning a fully concretized `(top, right, bottom,
    /// left)` tuple in pt.
    #[inline]
    pub fn resolve(&self, parent_pt: f64, anchors: LengthAnchors) -> (f64, f64, f64, f64) {
        (
            self.top.resolve(parent_pt, anchors),
            self.right.resolve(parent_pt, anchors),
            self.bottom.resolve(parent_pt, anchors),
            self.left.resolve(parent_pt, anchors),
        )
    }

    /// Resolve against `parent_pt`, then swap the `left` and `right`
    /// components when `is_rtl` is true.
    ///
    /// Used at the callsites that treat a class-supplied `.left` /
    /// `.right` as **logical** start / end sides (block-level
    /// `padding`, `margin`, `border_width` on paragraphs, headings,
    /// blockquotes, list containers). A blockquote class that sets
    /// `border_width.left = 3` semantically means "start-side bar";
    /// under Rtl that bar has to paint on the physical right, so this
    /// helper swaps the two before downstream code reads the tuple.
    ///
    /// Directional swap is opt-in per callsite — physical primitives
    /// (`Element::Inherit`, chrome axes, geom rects) still use
    /// [`Self::resolve`].
    #[inline]
    pub fn resolve_for_direction(
        &self,
        parent_pt: f64,
        is_rtl: bool,
        anchors: LengthAnchors,
    ) -> (f64, f64, f64, f64) {
        let (t, r, b, l) = self.resolve(parent_pt, anchors);
        if is_rtl {
            (t, l, b, r)
        } else {
            (t, r, b, l)
        }
    }

    /// A zero-length margin on every side.
    pub const ZERO: Margin = Margin::all(Length::Abs(0.0));
}

impl Default for Margin {
    /// Zero on every side.
    fn default() -> Self {
        Self::ZERO
    }
}

/// Sparse per-side override for a [`Margin`]: a `Some` side overrides,
/// a `None` side inherits the base margin's side. Sparse theme layers
/// (`TextElement::margin`, `ThemePart::margin`, table padding
/// overrides) carry this type so overriding one side never restates
/// the other three — the same per-side granularity
/// `RectElement::border_widths_pt` gives borders.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct MarginPart {
    /// Top edge override.
    pub top: Option<Length>,
    /// Right edge override.
    pub right: Option<Length>,
    /// Bottom edge override.
    pub bottom: Option<Length>,
    /// Left edge override.
    pub left: Option<Length>,
}

impl MarginPart {
    /// Construct with all four sides overridden to `v`.
    #[inline]
    pub const fn all(v: Length) -> Self {
        Self {
            top: Some(v),
            right: Some(v),
            bottom: Some(v),
            left: Some(v),
        }
    }

    /// Construct with explicit per-side overrides.
    #[inline]
    pub const fn new(top: Length, right: Length, bottom: Length, left: Length) -> Self {
        Self {
            top: Some(top),
            right: Some(right),
            bottom: Some(bottom),
            left: Some(left),
        }
    }

    /// Merge `self` over `parent`: a set side wins, an unset side
    /// keeps the parent's override.
    pub fn cascade(&self, parent: &Self) -> Self {
        Self {
            top: self.top.or(parent.top),
            right: self.right.or(parent.right),
            bottom: self.bottom.or(parent.bottom),
            left: self.left.or(parent.left),
        }
    }

    /// Fill every unset side from `base`, producing a concrete margin.
    pub fn collapse(&self, base: Margin) -> Margin {
        Margin {
            top: self.top.unwrap_or(base.top),
            right: self.right.unwrap_or(base.right),
            bottom: self.bottom.unwrap_or(base.bottom),
            left: self.left.unwrap_or(base.left),
        }
    }

    /// Resolve every side against `parent_pt`, returning a fully
    /// concretized `(top, right, bottom, left)` tuple in pt. An unset
    /// side resolves to zero — a fully cascaded part has every side
    /// pinned by the concrete defaults, so zero is a defensive
    /// fallback for hand-built parts only.
    #[inline]
    pub fn resolve(&self, parent_pt: f64, anchors: LengthAnchors) -> (f64, f64, f64, f64) {
        let side = |s: Option<Length>| s.unwrap_or(Length::Abs(0.0)).resolve(parent_pt, anchors);
        (
            side(self.top),
            side(self.right),
            side(self.bottom),
            side(self.left),
        )
    }

    /// `true` when no side is overridden.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.top.is_none() && self.right.is_none() && self.bottom.is_none() && self.left.is_none()
    }

    /// Every side overridden to zero.
    pub const ZERO: MarginPart = MarginPart::all(Length::Abs(0.0));
}

impl From<Margin> for MarginPart {
    /// A part overriding all four sides to the margin's values.
    fn from(m: Margin) -> Self {
        Self::new(m.top, m.right, m.bottom, m.left)
    }
}

// ─── Palette ────────────────────────────────────────────────────────────────

/// Three semantic color anchors that every theme element references,
/// plus a free-form map of **named colors** — each defined in palette
/// terms (anchors and mixes of them included) and addressed by theme
/// elements as [`ThemeColor::Named`]. The named map is where a theme's
/// grey levels live: the default palette registers the `theme_gray`
/// ramp so every consumer references one name, and changing a level
/// is one edit rather than a sweep of literals.
///
/// - `paper` — background anchor (panel + plot backgrounds, light grids
///   in light themes / dark grids in dark themes).
/// - `ink` — foreground anchor (text, axis lines, panel borders,
///   default stroke color for geoms).
/// - `accent` — highlight anchor (default fill color for geoms when
///   no fill channel is bound; legend / strip accents).
///
/// The default ramp, all paper → ink mixes:
///
/// | name | level | use in the default theme |
/// |---|---|---|
/// | `"panel"` | 0.08 (grey92) | panel fill, legend key swatch, table body fill |
/// | `"strip"` | 0.15 (grey85) | facet strip, table row groups / spanner / grand summary |
/// | `"strip_text"` | 0.9 (grey10) | strip and table row-group text |
/// | `"tick"` | 0.8 (grey20) | tick marks, `bw()`'s borders |
/// | `"tick_text"` | 0.7 (grey30) | tick labels |
/// | `"grid"` | 0.0 (paper) | panel grid lines, the default table's rules |
#[derive(Debug, Clone, PartialEq)]
pub struct Palette {
    /// Background anchor.
    pub paper: Color,
    /// Foreground anchor.
    pub ink: Color,
    /// Highlight anchor.
    pub accent: Color,
    /// Named colors addressable as [`ThemeColor::Named`]. Definitions
    /// may reference the anchors, mixes and other named colors; an
    /// unknown name or a reference cycle resolves to `ink`.
    ///
    /// Held by value, so cloning a palette clones the map. Hot paths
    /// that key on a palette — the rich-text shaping cache — intern it
    /// once and compare by id rather than cloning or comparing the map
    /// per lookup.
    pub named: std::collections::BTreeMap<String, ThemeColor>,
}

impl Palette {
    /// Construct a palette from explicit anchors, registering the
    /// default named ramp (see the type docs). Redefine a level with
    /// [`Self::set_named`]; start from an empty map by clearing
    /// `named` directly.
    #[inline]
    pub fn new(paper: Color, ink: Color, accent: Color) -> Self {
        Self {
            paper,
            ink,
            accent,
            named: Self::default_named(),
        }
    }

    /// Register or replace a named color. Existing elements referencing
    /// the name resolve against the new definition at next render.
    pub fn set_named(&mut self, name: impl Into<String>, color: ThemeColor) {
        self.named.insert(name.into(), color);
    }

    /// The default theme's named ramp — ggplot2's `theme_gray` grey
    /// levels as paper → ink mixes (see the type docs for the table).
    fn default_named() -> std::collections::BTreeMap<String, ThemeColor> {
        let grey = |t: f64| ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, t);
        [
            ("panel", grey(0.08)),
            ("strip", grey(0.15)),
            ("strip_text", grey(0.9)),
            ("tick", grey(0.8)),
            ("tick_text", grey(0.7)),
            ("grid", grey(0.0)),
        ]
        .into_iter()
        .map(|(name, color)| (name.to_string(), color))
        .collect()
    }
}

impl Default for Palette {
    /// Light palette: pure-white paper, black ink, muted-blue accent,
    /// and the default named ramp. Paper at 1.0 lets
    /// `ThemeColor::mix(Paper, Ink, t)` produce exact grey-`100*(1-t)`
    /// levels — so theme defaults can address ggplot2 anchor greys
    /// (grey92, grey85, grey30, …) directly.
    fn default() -> Self {
        Self::new(
            rgb(1.0, 1.0, 1.0),
            rgb(0.0, 0.0, 0.0),
            rgb(0.20, 0.45, 0.85),
        )
    }
}

/// Sparse palette override — the palette analogue of a theme part.
/// Each anchor overrides individually, and `named` merges per entry
/// over the base palette's map, so a part can add one named color
/// without restating the ramp it sits beside.
///
/// A named definition is stored as written and resolves against the
/// *merged* map at draw time: one that references the very name it
/// redefines forms a resolution cycle and falls back to `ink`, the
/// same as any other cycle. To redefine a level in terms of its base
/// definition reads the palette's current definition — substituted at
/// apply time, so the same part re-levels whatever palette it lands on.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PalettePart {
    /// Background-anchor override.
    pub paper: Option<Color>,
    /// Foreground-anchor override.
    pub ink: Option<Color>,
    /// Highlight-anchor override.
    pub accent: Option<Color>,
    /// Per-entry merge over the base palette's named map: a `Some`
    /// definition inserts or replaces the entry, a `None` removes it.
    pub named: std::collections::BTreeMap<String, Option<ThemeColor>>,
}

impl PalettePart {
    /// `true` when the part carries no override.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.paper.is_none() && self.ink.is_none() && self.accent.is_none() && self.named.is_empty()
    }

    /// Apply onto `palette`: set anchors win; named entries merge —
    /// `Some` inserts or replaces, `None` removes. A definition that
    /// references the name it replaces reads the palette's current
    /// definition: the self-reference is substituted before the entry
    /// is inserted, one level deep.
    pub fn apply(&self, palette: &mut Palette) {
        if let Some(c) = self.paper {
            palette.paper = c;
        }
        if let Some(c) = self.ink {
            palette.ink = c;
        }
        if let Some(c) = self.accent {
            palette.accent = c;
        }
        for (name, def) in &self.named {
            match def {
                Some(color) => {
                    let mut color = color.clone();
                    if let Some(base_def) = palette.named.get(name) {
                        substitute_named_self_reference(&mut color, name, base_def);
                    }
                    palette.named.insert(name.clone(), color);
                }
                None => {
                    palette.named.remove(name);
                }
            }
        }
    }

    /// The part that means "`self` layered over `base`": set anchors
    /// win, and named entries compose per entry — a removal in
    /// `self` wins over a definition in `base`, a definition over a
    /// removal redefines the entry.
    pub fn merged_over(&self, base: &Self) -> Self {
        let mut named = base.named.clone();
        for (name, def) in &self.named {
            named.insert(name.clone(), def.clone());
        }
        Self {
            paper: self.paper.or(base.paper),
            ink: self.ink.or(base.ink),
            accent: self.accent.or(base.accent),
            named,
        }
    }
}

/// Replace every `Named(name)` in `color` with `base_def` — the
/// self-reference rule: an entry naming the entry it replaces reads
/// the definition currently in place.
fn substitute_named_self_reference(color: &mut ThemeColor, name: &str, base_def: &ThemeColor) {
    match color {
        ThemeColor::Named(n) if n == name => *color = base_def.clone(),
        ThemeColor::Mix(a, b, _, _) => {
            substitute_named_self_reference(a, name, base_def);
            substitute_named_self_reference(b, name, base_def);
        }
        ThemeColor::Alpha(inner, _) => substitute_named_self_reference(inner, name, base_def),
        _ => {}
    }
}

impl From<Palette> for PalettePart {
    /// A part that reproduces the palette exactly — every anchor set,
    /// every named entry carried as a `Some` definition.
    fn from(p: Palette) -> Self {
        Self {
            paper: Some(p.paper),
            ink: Some(p.ink),
            accent: Some(p.accent),
            named: p.named.into_iter().map(|(k, v)| (k, Some(v))).collect(),
        }
    }
}

/// A colour expressed in palette terms. Resolved to a concrete `Color`
/// at draw time against the effective theme's [`Palette`].
#[derive(Debug, Clone, PartialEq)]
pub enum ThemeColor {
    /// A concrete colour locked to its literal value regardless of
    /// palette.
    Fixed(Color),
    /// The palette's `paper` anchor.
    Paper,
    /// The palette's `ink` anchor.
    Ink,
    /// The palette's `accent` anchor.
    Accent,
    /// Linear interpolation between two `ThemeColor`s through the given
    /// [`ColorSpace`]. `t = 0` returns `a`, `t = 1` returns `b`.
    /// [`ThemeColor::mix`] builds this with [`ColorSpace::Srgb`], which is
    /// what addresses palette anchors by channel fraction (`mix(Paper,
    /// Ink, 0.08)` is grey92 against the default palette).
    Mix(Box<ThemeColor>, Box<ThemeColor>, f64, ColorSpace),
    /// Same colour, modulated alpha. `Alpha(inner, a)` multiplies the
    /// resolved colour's alpha channel by `a`.
    Alpha(Box<ThemeColor>, f32),
    /// A color looked up by name in the palette's [`Palette::named`]
    /// map at resolve time. Themes register their grey levels under
    /// names so every consumer shares one definition; users may add
    /// their own. An unknown name — or a reference cycle through other
    /// named colors — resolves to the palette's `ink`.
    Named(String),
}

/// Depth cap on [`ThemeColor::Named`] resolution — a named color may
/// reference another named color, so a cycle would otherwise recurse
/// forever. Past the cap the reference resolves to `ink`, the same
/// fallback as an unknown name.
const MAX_NAMED_DEPTH: u8 = 8;

impl ThemeColor {
    /// Materialize a concrete `Color` against `palette`. Cheap — a
    /// few floating-point ops at worst.
    pub fn resolve(&self, palette: &Palette) -> Color {
        self.resolve_at(palette, 0)
    }

    /// [`Self::resolve`] with a named-reference depth budget; see
    /// [`MAX_NAMED_DEPTH`].
    fn resolve_at(&self, palette: &Palette, depth: u8) -> Color {
        match self {
            ThemeColor::Fixed(c) => *c,
            ThemeColor::Paper => palette.paper,
            ThemeColor::Ink => palette.ink,
            ThemeColor::Accent => palette.accent,
            ThemeColor::Mix(a, b, t, space) => lerp_color(
                a.resolve_at(palette, depth),
                b.resolve_at(palette, depth),
                *t,
                *space,
            ),
            ThemeColor::Alpha(inner, a) => {
                let c = inner.resolve_at(palette, depth);
                let [r, g, b, alpha] = c.components;
                Color::new([r, g, b, alpha * a])
            }
            ThemeColor::Named(name) => {
                if depth >= MAX_NAMED_DEPTH {
                    return palette.ink;
                }
                match palette.named.get(name) {
                    Some(c) => c.resolve_at(palette, depth + 1),
                    None => palette.ink,
                }
            }
        }
    }

    /// Mix two `ThemeColor`s in sRGB — the space that makes `t` a channel
    /// fraction between the two anchors, so palette greys land on their
    /// nominal levels.
    #[inline]
    pub fn mix(a: ThemeColor, b: ThemeColor, t: f64) -> Self {
        ThemeColor::Mix(Box::new(a), Box::new(b), t, ColorSpace::Srgb)
    }

    /// Mix two `ThemeColor`s in an explicit space. Use for a perceptually
    /// even blend between two saturated anchors, where [`Self::mix`]'s
    /// channel arithmetic would read as a dip in lightness.
    #[inline]
    pub fn mix_in(a: ThemeColor, b: ThemeColor, t: f64, space: ColorSpace) -> Self {
        ThemeColor::Mix(Box::new(a), Box::new(b), t, space)
    }

    /// `ThemeColor::Alpha(inner, a)` constructor without the `Box::new`
    /// noise.
    #[inline]
    pub fn alpha(inner: ThemeColor, a: f32) -> Self {
        ThemeColor::Alpha(Box::new(inner), a)
    }

    /// Reference a named color in the palette's [`Palette::named`] map.
    #[inline]
    pub fn named(name: impl Into<String>) -> Self {
        ThemeColor::Named(name.into())
    }
}

// ─── Alignment ──────────────────────────────────────────────────────────────

/// Horizontal alignment — for text justification within a slot, and
/// for `hjust`-style anchor positioning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HAlign {
    /// Align with the start edge (left in left-to-right scripts).
    #[default]
    Start,
    /// Centre within the slot.
    Center,
    /// Align with the end edge (right in left-to-right scripts).
    End,
    /// Stretch lines to fill the slot width.
    Justify,
}

/// Vertical alignment — for text baseline positioning within a slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum VAlign {
    /// Align with the top edge of the slot.
    Top,
    /// Centre vertically within the slot.
    #[default]
    Middle,
    /// Align with the alphabetic baseline within the slot.
    Baseline,
    /// Align with the bottom edge of the slot.
    Bottom,
}

// ─── Font description ───────────────────────────────────────────────────────

/// Generic font-family categories mirroring the CSS surface. The host
/// shaper resolves each to a concrete face — independent of any specific
/// named family.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GenericFamilyKind {
    /// Serifed faces — Times-like.
    Serif,
    /// Sans-serif faces — Helvetica-like.
    SansSerif,
    /// Monospaced faces.
    Mono,
    /// Cursive / script faces.
    Cursive,
    /// Decorative / fantasy faces.
    Fantasy,
    /// Operating-system UI font.
    SystemUi,
}

/// One entry in a font-family fallback chain. Named entries reference a
/// specific face by string; generic entries pick a CSS-style category.
#[derive(Clone, Debug, PartialEq)]
pub enum FontFamilyEntry {
    /// A specific named family (e.g. `"Helvetica"`).
    Named(String),
    /// A generic family category.
    Generic(GenericFamilyKind),
}

/// Style axis — upright, italic, or oblique with a slant angle in degrees.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub enum FontStyleKind {
    /// Upright glyphs.
    #[default]
    Normal,
    /// Italic — a distinct set of slanted glyphs.
    Italic,
    /// Oblique — upright glyphs slanted by the given angle in degrees.
    Oblique(f32),
}

/// OpenType feature setting (4-byte tag + `u16` value).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FontFeatureSetting {
    /// OpenType feature tag — e.g. `*b"liga"`.
    pub tag: [u8; 4],
    /// Feature value (0 = off, 1 = on, stylistic-set indices for `ssXX`).
    pub value: u16,
}

/// Variable-font axis assignment (4-byte tag + `f32` value).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FontVariationSetting {
    /// Variable-font axis tag — e.g. `*b"wght"`.
    pub tag: [u8; 4],
    /// Axis position (units are axis-specific).
    pub value: f32,
}

/// How a face was *asked* for, as a CSS-shaped description.
///
/// A backend that emits text as text — SVG, and a future PDF — needs to
/// name the font it is referencing, and the name exists only in the
/// request: the resolved face carries its family in its own `name`
/// table, which the shaper does not surface. So this travels beside the
/// resolved face rather than being derived from it, and it means the
/// same thing CSS `font-family` means.
#[derive(Clone, Debug, PartialEq)]
pub struct FontSpec {
    /// Fallback chain, most preferred first. Mirrors CSS `font-family`.
    pub families: Vec<FontFamilyEntry>,
    /// CSS numeric weight (400 normal, 700 bold).
    pub weight: u16,
    /// Upright, italic, or oblique.
    pub style: FontStyleKind,
    /// CSS `font-width` ratio — 1.0 is normal.
    pub width: f32,
    /// Letter spacing in 1/1000 em. Already folded into the shaped
    /// advances; carried so a backend can restate it.
    pub tracking: f32,
    /// Size in points, before the DPI conversion the shaped run carries.
    pub size_pt: f32,
    /// OpenType feature toggles applied to the run.
    pub features: Vec<FontFeatureSetting>,
    /// Variable-font axis values applied to the run.
    pub variations: Vec<FontVariationSetting>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mix_addresses_palette_greys_by_channel_fraction() {
        // `mix(Paper, Ink, 0.08)` has to land on grey92 against the
        // default white-paper / black-ink palette — that's how the
        // built-in themes name ggplot2's anchor greys.
        let grey =
            ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, 0.08).resolve(&Palette::default());
        for c in &grey.components[0..3] {
            assert!((c - 0.92).abs() < 1e-5, "expected grey92, got {grey:?}");
        }
    }

    /// A palette whose three anchors are primaries, so a resolved
    /// channel names which anchor it came from.
    fn primary_palette() -> Palette {
        Palette::new(rgb(1.0, 0.0, 0.0), rgb(0.0, 0.0, 1.0), rgb(0.0, 1.0, 0.0))
    }

    #[track_caller]
    fn assert_components(got: Color, want: [f32; 4]) {
        for (i, (g, w)) in got.components.iter().zip(want.iter()).enumerate() {
            assert!(
                (g - w).abs() < 1e-6,
                "component {i}: got {got:?}, want {want:?}"
            );
        }
    }

    #[test]
    fn a_mix_nested_in_a_mix_resolves_before_the_outer_blend() {
        // Half paper / half ink, then half of that toward ink again.
        let c = ThemeColor::mix(
            ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, 0.5),
            ThemeColor::Ink,
            0.5,
        )
        .resolve(&Palette::default());
        assert_components(c, [0.25, 0.25, 0.25, 1.0]);
    }

    #[test]
    fn mixing_two_mixes_averages_their_resolved_colors() {
        let c = ThemeColor::mix(
            ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, 0.25),
            ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, 0.75),
            0.5,
        )
        .resolve(&Palette::default());
        assert_components(c, [0.5, 0.5, 0.5, 1.0]);
    }

    #[test]
    fn nested_mixes_address_the_supplied_palette_anchors() {
        // Half paper (red) / half accent (green), then half toward ink
        // (blue).
        let c = ThemeColor::mix(
            ThemeColor::mix(ThemeColor::Paper, ThemeColor::Accent, 0.5),
            ThemeColor::Ink,
            0.5,
        )
        .resolve(&primary_palette());
        assert_components(c, [0.25, 0.25, 0.5, 1.0]);
    }

    #[test]
    fn nested_alphas_multiply_rather_than_replace() {
        let c = ThemeColor::alpha(ThemeColor::alpha(ThemeColor::Accent, 0.5), 0.5)
            .resolve(&primary_palette());
        assert_components(c, [0.0, 1.0, 0.0, 0.25]);
    }

    #[test]
    fn alpha_scales_a_fixed_colors_own_alpha() {
        let c = ThemeColor::alpha(ThemeColor::Fixed(Color::new([0.2, 0.4, 0.6, 0.5])), 0.5)
            .resolve(&Palette::default());
        assert_components(c, [0.2, 0.4, 0.6, 0.25]);
    }

    #[test]
    fn alpha_wrapping_a_mix_keeps_the_blended_channels() {
        let c = ThemeColor::alpha(
            ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, 0.25),
            0.4,
        )
        .resolve(&Palette::default());
        assert_components(c, [0.75, 0.75, 0.75, 0.4]);
    }

    #[test]
    fn a_mix_interpolates_the_alpha_of_its_nested_operands() {
        let c = ThemeColor::mix(
            ThemeColor::alpha(ThemeColor::Paper, 0.0),
            ThemeColor::Paper,
            0.5,
        )
        .resolve(&Palette::default());
        assert_components(c, [1.0, 1.0, 1.0, 0.5]);
    }

    #[test]
    fn mix_defaults_to_srgb_and_mix_in_overrides_it() {
        assert!(matches!(
            ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, 0.5),
            ThemeColor::Mix(_, _, _, ColorSpace::Srgb)
        ));
        let ok = ThemeColor::mix_in(ThemeColor::Paper, ThemeColor::Ink, 0.5, ColorSpace::Oklab);
        assert!(matches!(ok, ThemeColor::Mix(_, _, _, ColorSpace::Oklab)));
        let palette = Palette::default();
        assert_ne!(
            ok.resolve(&palette),
            ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, 0.5).resolve(&palette)
        );
    }
}
