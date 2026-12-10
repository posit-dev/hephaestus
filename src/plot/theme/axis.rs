//! [`AxisTheme`] — the bundle of elements that describe an "axis-like"
//! chrome surface — and its three-layer cascade.
//!
//! Every axis-like surface in hephaestus follows the same structural
//! pattern: optional baseline, ticks + minor ticks, tick labels,
//! title, plus the tick lengths and tick-label gap. This applies to
//! plot axes (one `AxisTheme` per (channel, side) of the panel) and
//! legends (one `AxisTheme` per `LegendTheme`, covering tick labels
//! beside keys / ticks alongside a colorbar / etc.). Capturing the
//! pattern once means a user who wants "thicker tick marks
//! everywhere" sets it on the shared `AxisTheme` root and it
//! propagates to plot axes and legend bar ticks alike.

use super::element::{Element, Rotation};
use super::font::FontSpec;
use super::length::Length;
use super::palette::ThemeColor;
use super::{LineElement, TextElement};

/// Where a piece of axis chrome — the title, or the tick-label rail —
/// sits relative to the panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TitleLocation {
    /// The chrome sits in the outer slot, beyond the panel edge, on
    /// the side of the panel the axis draws against. The default for
    /// Cartesian axes.
    #[default]
    Outside,
    /// The chrome sits inside the panel, flush against the axis's
    /// edge, and reserves no outer slot space. Useful for compact
    /// plots and projection styles that keep chrome near the axis
    /// baseline.
    Inside,
}

/// Sparse axis theme — every field overrides the parent layer
/// when set, falls through when `None` / `Inherit`.
///
/// `Element<T>` fields use `Inherit` to mean "no opinion" (since
/// the variant already encodes the three-way Inherit / Blank / Set
/// distinction); plain typed fields wrap in `Option<...>` so partial
/// overrides cascade per-field without clobbering the rest. After
/// the three-layer cascade in [`PerAxis::resolve`], any remaining
/// `None` falls back to [`axis_concrete_defaults`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AxisTheme {
    /// Axis title. For plot axes, this is the axis's textual label;
    /// for legends, the legend's overall title sits elsewhere
    /// (`LegendTheme.title`) and `AxisTheme.title` is ignored.
    pub title: Element<TextElement>,
    /// Tick labels. For plot axes these are tick labels; for
    /// standard legends they double as key labels.
    pub text: Element<TextElement>,
    /// Baseline. Set to `Element::Blank` when the surface has no
    /// baseline (most legends).
    pub line: Element<LineElement>,
    /// Major tick marks.
    pub ticks: Element<LineElement>,
    /// Minor tick marks. Typically only used by continuous scales.
    pub ticks_minor: Element<LineElement>,
    /// Major-tick length. **Sign flips direction**: positive extends
    /// outward (away from the panel); negative extends inward.
    pub tick_length: Option<Length>,
    /// Minor-tick length. Sign behaves the same way as
    /// `tick_length`.
    pub tick_length_minor: Option<Length>,
    /// Gap between the end of a tick and the near edge of its label
    /// (always positive — labels sit on the side the tick extends
    /// to).
    pub tick_gap: Option<Length>,
    /// Gap between the outer edge of the tick-label rail and the
    /// near edge of the axis title. Distinct from the title element's
    /// `margin` (which controls space around the title in its own
    /// local frame) so polar / rotated chrome can position the
    /// title at a known rail-distance regardless of orientation.
    pub title_gap: Option<Length>,
    /// Where the axis title sits relative to the panel.
    pub title_location: Option<TitleLocation>,
    /// Where the tick-label rail sits relative to the panel.
    /// `Inside` draws the labels just within the panel edge — past
    /// the tick end when ticks also point inward (negative
    /// [`Self::tick_length`]), else past the baseline — and reserves
    /// only the outward tick extent in the axis slot. Independent of
    /// [`Self::title_location`], so the two can flip separately.
    pub label_location: Option<TitleLocation>,
}

/// Default major tick mark length, pt. Matches ggplot2's
/// `axis.ticks.length = half_line / 2` at base size 11pt.
pub const DEFAULT_TICK_LENGTH_PT: f64 = 2.75;
/// Default minor tick mark length, pt — half the major.
pub const DEFAULT_MINOR_TICK_LENGTH_PT: f64 = 1.375;
/// Default gap between tick mark end and label near edge, pt.
/// Matches ggplot2's `0.8 * half_line / 2` axis-text margin.
pub const DEFAULT_TICK_GAP_PT: f64 = 2.2;
/// Default gap between tick-label rail outer edge and axis-title
/// near edge, pt. Matches ggplot2's `half_line / 2` axis-title
/// margin.
pub const DEFAULT_TITLE_GAP_PT: f64 = 2.75;
/// Default axis-title font size, pt — same as the root text size
/// (ggplot2's `axis.title` inherits `base_size`).
pub const DEFAULT_AXIS_TITLE_SIZE_PT: f64 = super::element::DEFAULT_TEXT_SIZE_PT;

/// Concrete fallback values for an `AxisTheme` matching ggplot2's
/// `theme_gray()` defaults: no baseline (axis line blank), grey30
/// tick labels at `rel(0.8)`, grey20 tick marks, axis title at the
/// root text size rotated along the axis. Used as the safety net for
/// any field still `None` after the three-layer cascade.
fn build_axis_concrete_defaults() -> AxisTheme {
    let line = super::element::line_concrete_defaults();
    AxisTheme {
        // Axis titles read along the axis baseline — `Along` lets
        // the chrome resolve to 0° on Top / Bottom and 90° on
        // Left / Right (text reads up the column) without the
        // renderer special-casing vertical sides.
        title: Element::Set(TextElement {
            size_pt: Some(Length::Abs(DEFAULT_AXIS_TITLE_SIZE_PT)),
            angle: Some(Rotation::Along),
            color: Some(ThemeColor::Ink),
            font: FontSpec::default(),
            ..TextElement::default()
        }),
        text: Element::Set(TextElement {
            size_pt: Some(Length::Rel(0.8)),
            color: Some(ThemeColor::named("tick_text")),
            font: FontSpec::default(),
            ..TextElement::default()
        }),
        // ggplot2 theme_gray has `axis.line = element_blank()` —
        // the grey panel does the work the axis line otherwise
        // would.
        line: Element::Blank,
        ticks: Element::Set(LineElement {
            color: Some(ThemeColor::named("tick")),
            ..line.clone()
        }),
        ticks_minor: Element::Set(LineElement {
            color: Some(ThemeColor::named("tick")),
            ..line
        }),
        tick_length: Some(Length::Abs(DEFAULT_TICK_LENGTH_PT)),
        tick_length_minor: Some(Length::Abs(DEFAULT_MINOR_TICK_LENGTH_PT)),
        tick_gap: Some(Length::Abs(DEFAULT_TICK_GAP_PT)),
        title_gap: Some(Length::Abs(DEFAULT_TITLE_GAP_PT)),
        title_location: Some(TitleLocation::Outside),
        label_location: Some(TitleLocation::Outside),
    }
}

/// Three-layer axis cascade — `all` (every axis), `by_channel`
/// (every axis on a given channel), `by_channel_side` (a specific
/// (channel, side) axis).
///
/// Resolution walks `by_channel_side[ch][side]` → `by_channel[ch]`
/// → `all`, per `AxisTheme` field independently.
#[derive(Debug, Clone, PartialEq)]
pub struct PerAxis {
    /// Applies to every axis.
    pub all: AxisTheme,
    /// Per-channel override (sparse).
    pub by_channel: [AxisTheme; 2],
    /// Per-(channel, side) override (sparse, most specific).
    pub by_channel_side: [[AxisTheme; 2]; 2],
}

impl PerAxis {
    /// Construct with `all = root` and every override slot empty.
    pub fn new(root: AxisTheme) -> Self {
        Self {
            all: root,
            by_channel: [AxisTheme::default(), AxisTheme::default()],
            by_channel_side: [
                [AxisTheme::default(), AxisTheme::default()],
                [AxisTheme::default(), AxisTheme::default()],
            ],
        }
    }

    /// Resolve every `AxisTheme` field for `(ch, side)`, returning
    /// concrete values. Walks `by_channel_side[ch][side]` →
    /// `by_channel[ch]` → `all` → [`axis_concrete_defaults`],
    /// per-field.
    ///
    /// Use [`Self::resolve_with_root`] to continue the text cascade
    /// into a theme-wide root text element.
    pub fn resolve(&self, ch: u8, side: u8) -> ResolvedAxis {
        self.resolve_with_root(ch, side, None, None)
    }

    /// [`Self::resolve`] with `root_text` as the final parent of both
    /// text-shaped slots — the theme's own `text` element, so a
    /// figure-wide font or line height reaches axis titles and tick
    /// labels like it reaches every other text slot — and `root_line`
    /// as the final parent of the line-shaped slots, so the theme's
    /// root line reaches ticks and the baseline the same way.
    pub fn resolve_with_root(
        &self,
        ch: u8,
        side: u8,
        root_text: Option<&TextElement>,
        root_line: Option<&LineElement>,
    ) -> ResolvedAxis {
        let ci = ch as usize;
        let si = side as usize;
        debug_assert!(ci < 2 && si < 2, "channel/side out of range: {ch}, {side}");

        let defaults = axis_concrete_defaults();
        let axis_root_text = self.all.text.as_set();
        let axis_root_line = self.all.line.as_set();

        let by_ch = &self.by_channel[ci];
        let by_cs = &self.by_channel_side[ci][si];

        let title = cascade_element_chain(
            [&by_cs.title, &by_ch.title, &self.all.title],
            defaults.title.as_set(),
            &[axis_root_text, root_text],
        );
        let text = cascade_element_chain(
            [&by_cs.text, &by_ch.text, &self.all.text],
            defaults.text.as_set(),
            &[root_text],
        );
        let line = cascade_line_chain(
            [&by_cs.line, &by_ch.line, &self.all.line],
            defaults.line.as_set(),
            &[root_line],
        );
        let ticks = cascade_line_chain(
            [&by_cs.ticks, &by_ch.ticks, &self.all.ticks],
            defaults.ticks.as_set(),
            &[axis_root_line, root_line],
        );
        let ticks_minor = cascade_line_chain(
            [
                &by_cs.ticks_minor,
                &by_ch.ticks_minor,
                &self.all.ticks_minor,
            ],
            defaults.ticks_minor.as_set(),
            &[axis_root_line, root_line],
        );

        let tick_length = by_cs
            .tick_length
            .or(by_ch.tick_length)
            .or(self.all.tick_length)
            .or(defaults.tick_length)
            .expect("axis_concrete_defaults sets tick_length");
        let tick_length_minor = by_cs
            .tick_length_minor
            .or(by_ch.tick_length_minor)
            .or(self.all.tick_length_minor)
            .or(defaults.tick_length_minor)
            .expect("axis_concrete_defaults sets tick_length_minor");
        let tick_gap = by_cs
            .tick_gap
            .or(by_ch.tick_gap)
            .or(self.all.tick_gap)
            .or(defaults.tick_gap)
            .expect("axis_concrete_defaults sets tick_gap");
        let title_gap = by_cs
            .title_gap
            .or(by_ch.title_gap)
            .or(self.all.title_gap)
            .or(defaults.title_gap)
            .expect("axis_concrete_defaults sets title_gap");
        let title_location = by_cs
            .title_location
            .or(by_ch.title_location)
            .or(self.all.title_location)
            .or(defaults.title_location)
            .expect("axis_concrete_defaults sets title_location");
        let label_location = by_cs
            .label_location
            .or(by_ch.label_location)
            .or(self.all.label_location)
            .or(defaults.label_location)
            .expect("axis_concrete_defaults sets label_location");

        ResolvedAxis {
            title,
            text,
            line,
            ticks,
            ticks_minor,
            tick_length,
            tick_length_minor,
            tick_gap,
            title_gap,
            title_location,
            label_location,
        }
    }
}

impl Default for PerAxis {
    fn default() -> Self {
        Self::new(AxisTheme::default())
    }
}

impl AxisTheme {
    /// Resolve this single `AxisTheme` against the per-type concrete
    /// defaults — useful when a caller holds one `AxisTheme` rather
    /// than a [`PerAxis`] (legends, polar chrome). Equivalent to
    /// `PerAxis::new(self.clone()).resolve(0, 0)` but allocates less.
    pub fn resolved(&self) -> ResolvedAxis {
        PerAxis::new(self.clone()).resolve(0, 0)
    }

    /// [`Self::resolved`] with `root_text` as the final parent of both
    /// text-shaped slots, so a figure-wide font, colour or markdown
    /// switch reaches a legend's break labels the way it reaches an
    /// axis's — and `root_line` as the final parent of the tick slots.
    pub fn resolved_with_root(
        &self,
        root_text: Option<&TextElement>,
        root_line: Option<&LineElement>,
    ) -> ResolvedAxis {
        PerAxis::new(self.clone()).resolve_with_root(0, 0, root_text, root_line)
    }
}

/// Bundle of resolved [`AxisTheme`] fields for one (channel, side).
/// Returned by [`PerAxis::resolve`]; elements are owned (cascaded
/// through every layer including the type's concrete fallback) so
/// callers can read each field without re-walking the chain.
///
/// `Length` fields remain unresolved here — they're resolved against
/// the relevant parent at draw time (text size against base text,
/// tick length against the line root, etc.).
#[derive(Debug, Clone)]
pub struct ResolvedAxis {
    /// Axis title element, or `None` if Blank.
    pub title: Option<TextElement>,
    /// Tick label element, or `None`.
    pub text: Option<TextElement>,
    /// Baseline element, or `None`.
    pub line: Option<LineElement>,
    /// Major tick element, or `None`.
    pub ticks: Option<LineElement>,
    /// Minor tick element, or `None`.
    pub ticks_minor: Option<LineElement>,
    /// Major-tick length (sign flips direction).
    pub tick_length: Length,
    /// Minor-tick length (sign flips direction).
    pub tick_length_minor: Length,
    /// Gap between tick end and label near-edge.
    pub tick_gap: Length,
    /// Gap between the outer edge of the label rail and the axis
    /// title's near edge. Always positive.
    pub title_gap: Length,
    /// Axis-title placement.
    pub title_location: TitleLocation,
    /// Tick-label rail placement.
    pub label_location: TitleLocation,
}

/// Walk the cascade chain for a `TextElement` slot and merge into
/// a single owned `TextElement`. `Blank` at any level short-
/// circuits to `None`. `Set` accumulates into the running merged
/// element; `Inherit` skips. After the chain, the default-axis
/// element is the next fallback, then any cross-element root (e.g.
/// `theme.plot.axis.all.text` as the root for `theme.plot.axis.all.title`).
fn cascade_element_chain<const N: usize>(
    chain: [&Element<TextElement>; N],
    axis_default: Option<&TextElement>,
    extra_roots: &[Option<&TextElement>],
) -> Option<TextElement> {
    // Walk most-specific to least-specific. The first Blank short-
    // circuits to None; Set values merge child-over-parent via
    // TextElement::cascade. Inherit just skips that layer.
    let mut merged: Option<TextElement> = None;
    for e in chain {
        match e {
            Element::Blank => return None,
            Element::Set(v) => {
                merged = Some(match merged {
                    Some(m) => m.cascade(v),
                    None => v.clone(),
                });
            }
            Element::Inherit => {}
        }
    }
    if let Some(d) = axis_default {
        merged = Some(match merged {
            Some(m) => m.cascade(d),
            None => d.clone(),
        });
    }
    for r in extra_roots.iter().flatten() {
        merged = Some(match merged {
            Some(m) => m.cascade(r),
            None => (*r).clone(),
        });
    }
    merged
}

/// Same as [`cascade_element_chain`] but for `LineElement` slots.
fn cascade_line_chain<const N: usize>(
    chain: [&Element<LineElement>; N],
    axis_default: Option<&LineElement>,
    extra_roots: &[Option<&LineElement>],
) -> Option<LineElement> {
    let mut merged: Option<LineElement> = None;
    for e in chain {
        match e {
            Element::Blank => return None,
            Element::Set(v) => {
                merged = Some(match merged {
                    Some(m) => m.cascade(v),
                    None => v.clone(),
                });
            }
            Element::Inherit => {}
        }
    }
    if let Some(d) = axis_default {
        merged = Some(match merged {
            Some(m) => m.cascade(d),
            None => d.clone(),
        });
    }
    for r in extra_roots.iter().flatten() {
        merged = Some(match merged {
            Some(m) => m.cascade(r),
            None => (*r).clone(),
        });
    }
    merged
}

/// Built once. `PerAxis::resolve` reads it on every axis it resolves —
/// roughly ten times per plot per frame — and each construction builds
/// seven `Element`s carrying `FontSpec`s and linetype `Arc`s.
static AXIS_CONCRETE_DEFAULTS: std::sync::LazyLock<AxisTheme> =
    std::sync::LazyLock::new(build_axis_concrete_defaults);

/// Bottom-of-cascade concrete values for an [`AxisTheme`].
pub fn axis_concrete_defaults() -> AxisTheme {
    AXIS_CONCRETE_DEFAULTS.clone()
}

// ─── Axis parts ─────────────────────────────────────────────────────────────
//
// The sparse mirrors a theme part carries. `AxisThemePart` is sparse
// per slot and per field, with tri-state typed fields: `None` keeps
// the base, `Some(None)` clears back to no-opinion, `Some(Some(v))`
// sets. `PerAxisPart` mirrors the three cascade layers; a layer left
// empty has no opinion.

use super::element::{apply_slot, LineElementPart, TextElementPart};

/// Sparse mirror of [`AxisTheme`], carried by theme parts.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AxisThemePart {
    /// Optional axis-title override.
    pub title: Option<Element<TextElementPart>>,
    /// Optional tick-label override.
    pub text: Option<Element<TextElementPart>>,
    /// Optional baseline override.
    pub line: Option<Element<LineElementPart>>,
    /// Optional major-tick override.
    pub ticks: Option<Element<LineElementPart>>,
    /// Optional minor-tick override.
    pub ticks_minor: Option<Element<LineElementPart>>,
    /// Major-tick length: `None` keeps the base, `Some(None)` clears,
    /// `Some(Some(_))` sets.
    pub tick_length: Option<Option<Length>>,
    /// Minor-tick length, same convention as `tick_length`.
    pub tick_length_minor: Option<Option<Length>>,
    /// Tick ↔ label gap, same convention as `tick_length`.
    pub tick_gap: Option<Option<Length>>,
    /// Label rail ↔ title gap, same convention as `tick_length`.
    pub title_gap: Option<Option<Length>>,
    /// Title location, same convention as `tick_length`.
    pub title_location: Option<Option<TitleLocation>>,
    /// Tick-label location, same convention as `tick_length`.
    pub label_location: Option<Option<TitleLocation>>,
}

impl AxisThemePart {
    /// True when the part states nothing.
    pub fn is_empty(&self) -> bool {
        self == &AxisThemePart::default()
    }

    /// Apply this override in place onto `axis`.
    pub fn apply_to(&self, axis: &mut AxisTheme) {
        if let Some(ref part) = self.title {
            apply_slot(&mut axis.title, part);
        }
        if let Some(ref part) = self.text {
            apply_slot(&mut axis.text, part);
        }
        if let Some(ref part) = self.line {
            apply_slot(&mut axis.line, part);
        }
        if let Some(ref part) = self.ticks {
            apply_slot(&mut axis.ticks, part);
        }
        if let Some(ref part) = self.ticks_minor {
            apply_slot(&mut axis.ticks_minor, part);
        }
        if let Some(v) = self.tick_length {
            axis.tick_length = v;
        }
        if let Some(v) = self.tick_length_minor {
            axis.tick_length_minor = v;
        }
        if let Some(v) = self.tick_gap {
            axis.tick_gap = v;
        }
        if let Some(v) = self.title_gap {
            axis.title_gap = v;
        }
        if let Some(v) = self.title_location {
            axis.title_location = v;
        }
        if let Some(v) = self.label_location {
            axis.label_location = v;
        }
    }

    /// The part that means "`self` layered over `base`".
    pub fn merged_over(&self, base: &Self) -> Self {
        use super::element::compose_opt_slot as compose_opt;
        Self {
            title: compose_opt(&self.title, &base.title),
            text: compose_opt(&self.text, &base.text),
            line: compose_opt(&self.line, &base.line),
            ticks: compose_opt(&self.ticks, &base.ticks),
            ticks_minor: compose_opt(&self.ticks_minor, &base.ticks_minor),
            tick_length: self.tick_length.or(base.tick_length),
            tick_length_minor: self.tick_length_minor.or(base.tick_length_minor),
            tick_gap: self.tick_gap.or(base.tick_gap),
            title_gap: self.title_gap.or(base.title_gap),
            title_location: self.title_location.or(base.title_location),
            label_location: self.label_location.or(base.label_location),
        }
    }
}

/// Sparse mirror of [`PerAxis`], layer by layer. An untouched layer
/// has no opinion.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PerAxisPart {
    /// Overrides applying to every axis.
    pub all: AxisThemePart,
    /// Per-channel overrides: `[x, y]` (or `[theta, radius]`).
    pub by_channel: [AxisThemePart; 2],
    /// Per-(channel, side) overrides: `[[bottom, top], [left, right]]`.
    pub by_channel_side: [[AxisThemePart; 2]; 2],
}

impl PerAxisPart {
    /// True when every layer states nothing.
    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
            && self.by_channel.iter().all(AxisThemePart::is_empty)
            && self
                .by_channel_side
                .iter()
                .flatten()
                .all(AxisThemePart::is_empty)
    }

    /// Apply this override in place onto `per_axis`, layer by layer.
    pub fn apply_to(&self, per_axis: &mut PerAxis) {
        self.all.apply_to(&mut per_axis.all);
        for ch in 0..2 {
            self.by_channel[ch].apply_to(&mut per_axis.by_channel[ch]);
            for side in 0..2 {
                self.by_channel_side[ch][side].apply_to(&mut per_axis.by_channel_side[ch][side]);
            }
        }
    }

    /// The part that means "`self` layered over `base`".
    pub fn merged_over(&self, base: &Self) -> Self {
        Self {
            all: self.all.merged_over(&base.all),
            by_channel: [
                self.by_channel[0].merged_over(&base.by_channel[0]),
                self.by_channel[1].merged_over(&base.by_channel[1]),
            ],
            by_channel_side: [
                [
                    self.by_channel_side[0][0].merged_over(&base.by_channel_side[0][0]),
                    self.by_channel_side[0][1].merged_over(&base.by_channel_side[0][1]),
                ],
                [
                    self.by_channel_side[1][0].merged_over(&base.by_channel_side[1][0]),
                    self.by_channel_side[1][1].merged_over(&base.by_channel_side[1][1]),
                ],
            ],
        }
    }
}

impl super::element::SparsePart for AxisThemePart {
    fn merged_over(&self, base: &Self) -> Self {
        AxisThemePart::merged_over(self, base)
    }
}
impl super::element::SparsePart for PerAxisPart {
    fn merged_over(&self, base: &Self) -> Self {
        PerAxisPart::merged_over(self, base)
    }
}
