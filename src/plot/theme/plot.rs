//! [`PlotTheme`] — the plot-specific half of [`Theme`](super::theme::Theme).
//!
//! Everything here describes chrome only a `Plot` has: the panel and
//! its grid, axes, legends and facet strips, plus per-geom default
//! styles. General slots shared by plots and tables (palette, root
//! elements, titles, background, margin, padding) live on
//! [`Theme`](super::theme::Theme) itself. `PlotThemePart` is the
//! sparse mirror used for per-plot overrides through
//! [`ThemePart`](super::theme::ThemePart).

use std::collections::HashMap;

use super::axis::PerAxis;
use super::cascade::{PerChannel, Sided};
use super::element::{Element, LineElement, RectElement, TextElement};
use super::geom::GeomTheme;
use super::legend::LegendTheme;
use super::length::{Length, Margin, MarginPart};
use super::palette::ThemeColor;

/// Default gap between stacked legends on the same plot side, pt.
/// Shared by [`PlotTheme::default`] (which wraps it in `Length::Abs`)
/// and any chrome site that needs the bottom-of-cascade parent value
/// to resolve a `Length::Rel`.
pub const DEFAULT_LEGEND_SPACING_PT: f64 = 10.0;

/// Default gap between the panel-facing edge of the legend slot and
/// the legend's outer block, pt. Separate from
/// [`DEFAULT_LEGEND_SPACING_PT`]: this is the panel ↔ legend gap, that
/// one is legend ↔ legend.
pub const DEFAULT_LEGEND_GAP_PT: f64 = 10.0;

/// The plot-specific theme: panel chrome, axes, legends, strips and
/// geom defaults.
#[derive(Debug, Clone, PartialEq)]
pub struct PlotTheme {
    // ── Panel chrome ───────────────────────────────────────────────
    /// Panel background — the plotting area's fill.
    pub panel_background: Element<RectElement>,
    /// Panel border — outline drawn around the panel. Its fill and
    /// corner radius are ignored: the outline takes its radius from
    /// [`Self::panel_background`], so it always traces the fill and the
    /// clip.
    pub panel_border: Element<RectElement>,
    /// Major grid lines, per channel.
    pub panel_grid_major: PerChannel<LineElement>,
    /// Minor grid lines, per channel.
    pub panel_grid_minor: PerChannel<LineElement>,

    // ── Axis chrome ────────────────────────────────────────────────
    /// Per-(channel, side) axis theming. Cascade walks
    /// `by_channel_side[ch][side]` → `by_channel[ch]` → `all`,
    /// per `AxisTheme` field independently.
    pub axis: PerAxis,

    // ── Legend chrome ──────────────────────────────────────────────
    /// Default legend theme.
    pub legend: LegendTheme,
    /// Named legend variants. A `Legend` can opt into one via
    /// `Legend::theme_variant("name")`; the legend resolves through
    /// that variant instead of `theme.plot.legend`.
    pub legend_variants: HashMap<String, LegendTheme>,
    /// Gap between stacked legends on the same plot side.
    pub legend_spacing: Length,
    /// Gap between the panel-facing edge of the legend's slot and the
    /// legend block. Distinct from [`Self::legend_spacing`] (inter-
    /// legend) so users can tighten one without changing the other.
    pub legend_gap: Length,

    // ── Strip chrome (facet labels) ────────────────────────────────
    /// Strip background rect, per (channel, side).
    pub strip_background: Sided<RectElement>,
    /// Strip label text, per (channel, side).
    pub strip_text: Sided<TextElement>,
    /// Inner padding inside the strip rect.
    pub strip_padding: Margin,

    // ── Geom defaults ──────────────────────────────────────────────
    /// Per-geom default style values. Each geom reads from this when
    /// a channel binding doesn't supply the value.
    pub geom: GeomTheme,
}

impl Default for PlotTheme {
    /// Defaults mirror ggplot2's `theme_gray()`:
    /// - Grey92 panel fill with no border.
    /// - White grid lines — only visible where they cross the grey
    ///   panel.
    /// - No axis baseline; grey20 ticks; grey30 tick labels at
    ///   `rel(0.8)`.
    /// - Grey85 strip background, grey10 strip text at `rel(0.8)`.
    /// - Grey92 legend key swatch, no border.
    fn default() -> Self {
        use super::axis::axis_concrete_defaults;
        use super::element::Rotation;

        // The grey anchors are named palette colors, so one
        // `Palette::set_named` re-levels the panel, grid, strip and
        // table at once — see the `Palette` docs for the ramp.
        PlotTheme {
            // Grey92 panel fill, no border — the panel reads as a
            // tinted region within the white canvas.
            panel_background: Element::Set(RectElement {
                fill: Some(ThemeColor::named("panel")),
                color: None,
                linewidth_pt: Some(Length::Abs(0.0)),
                ..RectElement::default()
            }),
            panel_border: Element::Blank,
            // White grid lines on the grey panel — the signature
            // theme_gray look. Major at the base linewidth, minor
            // at half.
            panel_grid_major: PerChannel::new(LineElement {
                color: Some(ThemeColor::named("grid")),
                linewidth_pt: Some(Length::Abs(0.5)),
                ..LineElement::default()
            }),
            panel_grid_minor: PerChannel::new(LineElement {
                color: Some(ThemeColor::named("grid")),
                linewidth_pt: Some(Length::Abs(0.25)),
                ..LineElement::default()
            }),

            axis: PerAxis::new(axis_concrete_defaults()),

            legend: LegendTheme::default(),
            legend_variants: HashMap::new(),
            legend_spacing: Length::Abs(DEFAULT_LEGEND_SPACING_PT),
            legend_gap: Length::Abs(DEFAULT_LEGEND_GAP_PT),

            // Grey85 strip background, no border — distinct from
            // panel grey92 so the strip reads as a separate
            // labelling band.
            strip_background: Sided::new(RectElement {
                fill: Some(ThemeColor::named("strip")),
                color: None,
                linewidth_pt: Some(Length::Abs(0.0)),
                ..RectElement::default()
            }),
            // `Rotation::Along` makes strip text follow the panel
            // edge — horizontal on top / bottom, vertical on left /
            // right — so a vertical strip's column stays narrow.
            // Grey10 + `rel(0.8)` matches ggplot2's strip text.
            strip_text: Sided::new(TextElement {
                size_pt: Some(Length::Rel(0.8)),
                color: Some(ThemeColor::named("strip_text")),
                angle: Some(Rotation::Along),
                ..TextElement::default()
            }),
            strip_padding: Margin::all(Length::Abs(super::theme::HALF_LINE_PT)),

            geom: GeomTheme::default(),
        }
    }
}

impl PlotTheme {
    /// The null plot theme: every slot `Inherit`, every container
    /// empty, spacing zeroed, geom and legend defaults null. The plot
    /// half of [`Theme::null`](super::theme::Theme::null).
    pub fn null() -> Self {
        PlotTheme {
            panel_background: Element::Inherit,
            panel_border: Element::Inherit,
            panel_grid_major: PerChannel::default(),
            panel_grid_minor: PerChannel::default(),
            axis: PerAxis::default(),
            legend: LegendTheme::null(),
            legend_variants: HashMap::new(),
            legend_spacing: Length::Abs(0.0),
            legend_gap: Length::Abs(0.0),
            strip_background: Sided::default(),
            strip_text: Sided::default(),
            strip_padding: Margin::ZERO,
            geom: GeomTheme::null(),
        }
    }

    /// Resolve the [`LegendTheme`] for a legend that opted into the
    /// given variant name. Falls back to the default `legend` when
    /// the variant isn't registered.
    pub fn legend_for(&self, variant: Option<&str>) -> &LegendTheme {
        variant
            .and_then(|name| self.legend_variants.get(name))
            .unwrap_or(&self.legend)
    }
}

/// Sparse mirror of [`PlotTheme`] — every field is optional. Applied
/// through [`ThemePart`](super::theme::ThemePart) for per-`Plot`
/// overrides merged on top of the composition's theme at render time,
/// slot-by-slot and field-by-field: a part that blanks one grid
/// channel leaves every other grid slot alone.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlotThemePart {
    /// Optional panel-background override.
    pub panel_background: Option<Element<super::element::RectElementPart>>,
    /// Optional panel-border override.
    pub panel_border: Option<Element<super::element::RectElementPart>>,
    /// Optional major-grid override — merged slot by slot.
    pub panel_grid_major: Option<PerChannel<super::element::LineElementPart>>,
    /// Optional minor-grid override — merged slot by slot.
    pub panel_grid_minor: Option<PerChannel<super::element::LineElementPart>>,

    /// Optional axis override — merged layer by layer, field by field.
    pub axis: Option<super::axis::PerAxisPart>,

    /// Optional legend override — applied field-by-field.
    pub legend: Option<super::legend::LegendThemePart>,
    /// Optional named legend variants — merged per entry: a variant
    /// key in `part` merges field-by-field over the entry of the same
    /// name, or over the (already part-merged) base legend when the
    /// name isn't registered yet. A `None` entry removes the variant
    /// where the part lands.
    pub legend_variants: HashMap<String, Option<super::legend::LegendThemePart>>,
    /// Optional legend-spacing override.
    pub legend_spacing: Option<Length>,
    /// Optional legend-gap override (panel ↔ legend rail).
    pub legend_gap: Option<Length>,

    /// Optional strip-background override — merged slot by slot.
    pub strip_background: Option<Sided<super::element::RectElementPart>>,
    /// Optional strip-text override — merged slot by slot.
    pub strip_text: Option<Sided<super::element::TextElementPart>>,
    /// Optional strip-padding override — merged per side.
    pub strip_padding: Option<MarginPart>,

    /// Optional geom-defaults override — applied geom by geom, field
    /// by field.
    pub geom: Option<super::geom::GeomThemePart>,
}

impl PlotThemePart {
    /// True when the part states nothing.
    pub fn is_empty(&self) -> bool {
        self == &PlotThemePart::default()
    }

    /// Apply this override in place onto `plot`. Set fields on
    /// `self` win; unset fields leave `plot` untouched.
    pub fn apply(&self, plot: &mut PlotTheme) {
        if let Some(ref part) = self.panel_background {
            super::element::apply_slot(&mut plot.panel_background, part);
        }
        if let Some(ref part) = self.panel_border {
            super::element::apply_slot(&mut plot.panel_border, part);
        }
        if let Some(ref part) = self.panel_grid_major {
            part.apply_slots_to(&mut plot.panel_grid_major);
        }
        if let Some(ref part) = self.panel_grid_minor {
            part.apply_slots_to(&mut plot.panel_grid_minor);
        }
        if let Some(ref part) = self.axis {
            part.apply_to(&mut plot.axis);
        }
        if let Some(ref part) = self.legend {
            part.apply_to(&mut plot.legend);
        }
        for (name, variant_part) in &self.legend_variants {
            match variant_part {
                Some(variant_part) => {
                    let variant = plot
                        .legend_variants
                        .entry(name.clone())
                        .or_insert_with(|| plot.legend.clone());
                    variant_part.apply_to(variant);
                }
                None => {
                    plot.legend_variants.remove(name);
                }
            }
        }
        if let Some(v) = self.legend_spacing {
            plot.legend_spacing = v;
        }
        if let Some(v) = self.legend_gap {
            plot.legend_gap = v;
        }
        if let Some(ref part) = self.strip_background {
            part.apply_slots_to(&mut plot.strip_background);
        }
        if let Some(ref part) = self.strip_text {
            part.apply_slots_to(&mut plot.strip_text);
        }
        if let Some(ref part) = self.strip_padding {
            plot.strip_padding = part.collapse(plot.strip_padding);
        }
        if let Some(ref part) = self.geom {
            part.apply_to(&mut plot.geom);
        }
    }

    /// The part that means "`self` layered over `base`".
    pub fn merged_over(&self, base: &Self) -> Self {
        let mut legend_variants = base.legend_variants.clone();
        for (name, part) in &self.legend_variants {
            match part {
                // A removal wins over anything the base states.
                None => {
                    legend_variants.insert(name.clone(), None);
                }
                Some(part) => {
                    legend_variants
                        .entry(name.clone())
                        .and_modify(|existing| {
                            *existing = match existing {
                                Some(existing) => Some(part.merged_over(existing)),
                                // Redefine over the base's removal.
                                None => Some(part.clone()),
                            };
                        })
                        .or_insert_with(|| Some(part.clone()));
                }
            }
        }
        Self {
            panel_background: super::element::compose_opt_slot(
                &self.panel_background,
                &base.panel_background,
            ),
            panel_border: super::element::compose_opt_slot(&self.panel_border, &base.panel_border),
            panel_grid_major: merge_container(&self.panel_grid_major, &base.panel_grid_major),
            panel_grid_minor: merge_container(&self.panel_grid_minor, &base.panel_grid_minor),
            axis: super::element::merge_part(&self.axis, &base.axis),
            legend: super::element::merge_part(&self.legend, &base.legend),
            legend_variants,
            legend_spacing: self.legend_spacing.or(base.legend_spacing),
            legend_gap: self.legend_gap.or(base.legend_gap),
            strip_background: merge_container(&self.strip_background, &base.strip_background),
            strip_text: merge_container(&self.strip_text, &base.strip_text),
            strip_padding: super::element::merge_margin_part(
                &self.strip_padding,
                &base.strip_padding,
            ),
            geom: super::element::merge_part(&self.geom, &base.geom),
        }
    }
}

/// Compose two optional part containers, `own` over `base`, slot by
/// slot.
fn merge_container<C>(own: &Option<C>, base: &Option<C>) -> Option<C>
where
    C: Clone + MergesSlots,
{
    match (own, base) {
        (None, b) => b.clone(),
        (Some(o), Some(b)) => Some(o.merged_slots_over(b)),
        (Some(o), None) => Some(o.clone()),
    }
}

/// The container-composition contract [`merge_container`] relies on.
pub(crate) trait MergesSlots {
    /// The part container that means "`self` layered over `base`".
    fn merged_slots_over(&self, base: &Self) -> Self;
}
impl<P> MergesSlots for PerChannel<P>
where
    P: super::element::ElementPartOf,
{
    fn merged_slots_over(&self, base: &Self) -> Self {
        PerChannel::merged_slots_over(self, base)
    }
}
impl<P> MergesSlots for Sided<P>
where
    P: super::element::ElementPartOf,
{
    fn merged_slots_over(&self, base: &Self) -> Self {
        Sided::merged_slots_over(self, base)
    }
}

impl super::element::SparsePart for PlotThemePart {
    fn merged_over(&self, base: &Self) -> Self {
        PlotThemePart::merged_over(self, base)
    }
}
