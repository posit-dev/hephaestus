//! The top-level [`Theme`] struct + [`ThemePart`] sparse mirror.
//!
//! `Theme` holds the general slots every patch shares — the palette,
//! root elements, titles, background, margin and padding — alongside
//! two sub-themes: [`PlotTheme`] for plot-specific chrome (panel,
//! axes, legends, strips, geom defaults) and [`TableTheme`] for
//! tables. `ThemePart` is its sparse counterpart — every field is
//! `Option<>` — used to express partial overrides for one plot, table
//! or composition.

use std::sync::Arc;

use super::element::{AlignTo, Element, LineElement, RectElement, TextElement};
use super::length::{Length, LengthAnchors, Margin, MarginPart};
use super::palette::{Palette, PalettePart};
use super::plot::PlotTheme;
use super::table::TableTheme;
use crate::scales::Locale;

impl LengthAnchors {
    /// The anchors a theme's root elements imply: the root text size
    /// and lineheight and the root linewidth, resolved the way chrome
    /// resolves them — a field still `None` after the cascade reads
    /// its concrete default, and an anchored length inside the root
    /// elements themselves resolves against the concrete defaults, so
    /// anchors never depend on themselves.
    pub fn from_theme(theme: &Theme) -> Self {
        let text_size_pt = theme
            .text
            .size_pt
            .unwrap_or(Length::Abs(crate::style_vocab::DEFAULT_TEXT_SIZE_PT))
            .resolve(crate::style_vocab::DEFAULT_TEXT_SIZE_PT, Self::DEFAULT);
        let text_lineheight_pt = theme
            .text
            .lineheight
            .unwrap_or(Length::Rel(crate::style_vocab::DEFAULT_TEXT_LINEHEIGHT))
            .resolve(text_size_pt, Self::DEFAULT);
        let line_width_pt = theme
            .line
            .linewidth_pt
            .unwrap_or(Length::Abs(crate::style_vocab::DEFAULT_LINEWIDTH_PT))
            .resolve(crate::style_vocab::DEFAULT_LINEWIDTH_PT, Self::DEFAULT);
        Self {
            text_size_pt,
            text_lineheight_pt,
            line_width_pt,
        }
    }
}

/// ggplot2's `half_line = base_size / 2` — the primary spacing unit of
/// the built-in themes (patch padding, title margins, strip padding).
pub(crate) const HALF_LINE_PT: f64 = super::element::DEFAULT_TEXT_SIZE_PT / 2.0;

/// The full theme.
#[derive(Debug, Clone, PartialEq)]
pub struct Theme {
    /// Semantic color anchors. Every chrome color resolves through
    /// this.
    pub palette: Palette,

    // ── Root elements — inherited by every typed sub-element ───────
    /// Root text styling.
    pub text: TextElement,
    /// Root line styling.
    pub line: LineElement,
    /// Root rect styling.
    pub rect: RectElement,

    // ── Titles — shared by plots and tables ────────────────────────
    /// Title text, above the patch's content — a plot's panel, a
    /// table's grid, a composition's children.
    pub title: Element<TextElement>,
    /// Subtitle text (below the title).
    pub subtitle: Element<TextElement>,
    /// Caption text, below the patch's content.
    pub caption: Element<TextElement>,
    /// Which region the text slots (title, subtitle,
    /// caption) align to:
    /// - [`AlignTo::Panel`] — title / subtitle / caption span the
    ///   panel column only, so a centered title sits over the
    ///   plotting area regardless of left-axis chrome width.
    /// - [`AlignTo::Edge`] — they span the full plot interior
    ///   (everything inside `margin` + `padding`,
    ///   including axis chrome and legends), so a centered title
    ///   sits over the whole figure.
    ///
    /// Drives all three text slots as a unit — ggplot2's
    /// `plot.title.position` model.
    pub text_align_to: AlignTo,

    // ── Patch frame — shared by plots and tables ───────────────────
    /// Background rect of every patch, shared by plots and tables —
    /// fills the whole patch area (panel / table grid, chrome and
    /// padding; everything inside [`Self::margin`]) behind every other
    /// element.
    pub background: Element<RectElement>,
    /// Margin around every patch's outer edge, shared by plots and
    /// tables. Sizes the patch anatomy's outermost ring of tracks; sits
    /// **outside** [`Self::background`].
    pub margin: Margin,
    /// Padding inside the background of every patch, shared by plots
    /// and tables: the breathing room between the background's edge
    /// and the start of content (title, axes, legends, the table grid).
    /// Sizes the second-from-outermost ring of tracks; sits **inside**
    /// [`Self::background`].
    pub padding: Margin,

    // ── Sub-themes ─────────────────────────────────────────────────
    /// Plot-specific chrome: panel, grid lines, axes, legends,
    /// strips, and per-geom default styles.
    pub plot: PlotTheme,
    /// Table chrome: heading block, body rows, stub, rules.
    pub table: TableTheme,

    // ── Locale ─────────────────────────────────────────────────────
    /// Locale tag for label formatting (decimal / grouping
    /// separators, month / day names, AM / PM, first-day-of-week).
    /// Carried on the theme and through plot documents so a host's
    /// locale-aware `LabelFormatter` can read it; the built-in
    /// formatting in [`crate::plot::scale::Scale::format`] does not
    /// consult it.
    pub locale: Locale,

    // ── Rich-text ─────────────────────────────────────────────────
    /// Default style sheet used when a chrome slot or text geom
    /// resolves `markdown == Some(true)` without a per-site override.
    /// Shared across the plot's chrome, so every markdown-shaped
    /// slot uses the same defaults for `strong` / `em` / headings /
    /// list items / etc.
    ///
    pub rich_text: std::sync::Arc<crate::text::rich::RichTextStyleSheet>,
}

impl Default for Theme {
    /// Defaults mirror ggplot2's `theme_gray()`:
    /// - 11pt base text, black on white.
    /// - White plot background, no border. 5.5pt inner padding
    ///   (ggplot2's `plot.margin` — *padding* in hephaestus
    ///   terminology, since [`Self::margin`] is the
    ///   composition gap *outside* the background).
    /// - Bold `rel(1.2)` title left-aligned; left-aligned subtitle;
    ///   right-aligned `rel(0.8)` caption.
    /// - The plot sub-theme carries the grey panel, white grids and
    ///   the rest of the `theme_gray` chrome; the table matches the
    ///   panel look.
    fn default() -> Self {
        use super::element::{text_concrete_defaults, HAlign, VAlign};
        use super::font::{FontSpec, FontWeight};
        use super::length::Length;

        let palette = Palette::default();

        // Root text / line / rect — the parent every typed
        // sub-element cascades through before the per-type
        // concrete-default constants. Text and line are fully
        // populated; the root rect is deliberately inert — fill,
        // border color and border width all unset (ggplot2's root
        // rect is `fill = white, colour = NA`). A border exists only
        // where some element sets both its color and its width, so
        // cascading the root supplies dash / style / corner radius
        // but never conjures a fill or a border on an element that
        // set neither: a table cell's transparent background stays
        // transparent, and table widths and colors terminate at the
        // root line instead.
        let text = text_concrete_defaults();
        let line = super::element::line_concrete_defaults();
        let rect = RectElement {
            fill: None,
            color: None,
            linetype: Some(std::sync::Arc::from([])),
            style: Some(super::element::LineStyle::Single),
            corner_radius: Some(Length::Abs(0.0)),
            ..RectElement::default()
        };

        Theme {
            palette,
            text,
            line,
            rect,

            title: Element::Set(TextElement {
                size_pt: Some(Length::Rel(1.2)),
                font: FontSpec {
                    weight: Some(FontWeight::BOLD),
                    ..FontSpec::default()
                },
                align: Some(HAlign::Start),
                valign: Some(VAlign::Top),
                margin: Some(MarginPart::new(
                    Length::Abs(0.0),
                    Length::Abs(0.0),
                    Length::Abs(HALF_LINE_PT),
                    Length::Abs(0.0),
                )),
                ..TextElement::default()
            }),
            subtitle: Element::Set(TextElement {
                align: Some(HAlign::Start),
                valign: Some(VAlign::Top),
                margin: Some(MarginPart::new(
                    Length::Abs(0.0),
                    Length::Abs(0.0),
                    Length::Abs(HALF_LINE_PT),
                    Length::Abs(0.0),
                )),
                ..TextElement::default()
            }),
            caption: Element::Set(TextElement {
                size_pt: Some(Length::Rel(0.8)),
                align: Some(HAlign::End),
                valign: Some(VAlign::Top),
                margin: Some(MarginPart::new(
                    Length::Abs(HALF_LINE_PT),
                    Length::Abs(0.0),
                    Length::Abs(0.0),
                    Length::Abs(0.0),
                )),
                ..TextElement::default()
            }),
            text_align_to: AlignTo::default(),
            // White plot canvas behind everything. Border is
            // suppressed by zero linewidth — the chrome renderer
            // short-circuits when linewidth resolves to 0.
            background: Element::Set(RectElement {
                fill: Some(super::palette::ThemeColor::Paper),
                color: None,
                linewidth_pt: Some(Length::Abs(0.0)),
                ..RectElement::default()
            }),
            margin: Margin::ZERO,
            // ggplot2's `plot.margin` translates to our padding —
            // the breathing room *inside* the plot background.
            padding: Margin::all(Length::Abs(HALF_LINE_PT)),

            plot: PlotTheme::default(),
            // The table matches the panel: grey body with white
            // rules, row groups in the strip's grey, no outer box.
            table: TableTheme::default(),

            locale: Locale::default(),
            rich_text: std::sync::Arc::new(crate::text::rich::RichTextStyleSheet::new()),
        }
    }
}

impl Theme {
    /// The null theme: every slot `Inherit`, every root-element field
    /// unset, margins and paddings zeroed, geom / legend / table
    /// defaults null, an empty rich-text sheet, and a grayscale
    /// palette with no named colors. What a value falls back to is
    /// then a documented format constant — the element types'
    /// `*_concrete_defaults()` safety nets and the geom / legend
    /// `DEFAULT_*` constants — never a built-in variant's setting.
    /// This is the base a `complete: true` YAML theme merges over.
    pub fn null() -> Self {
        Self {
            // White paper, black ink, neutral gray accent — and no
            // named colors, so a name only exists if the file defines
            // it.
            palette: {
                let mut palette = Palette::new(
                    crate::color::rgb(1.0, 1.0, 1.0),
                    crate::color::rgb(0.0, 0.0, 0.0),
                    crate::color::rgb(0.5, 0.5, 0.5),
                );
                palette.named.clear();
                palette
            },
            text: TextElement::default(),
            line: LineElement::default(),
            rect: RectElement::default(),
            title: Element::Inherit,
            subtitle: Element::Inherit,
            caption: Element::Inherit,
            text_align_to: AlignTo::default(),
            background: Element::Inherit,
            margin: Margin::ZERO,
            padding: Margin::ZERO,
            plot: PlotTheme::null(),
            table: TableTheme::null(),
            locale: Locale::default(),
            // Empty, not the marquee-parity default: a `complete:
            // true` document's rendering must depend on the file
            // alone, so rich selectors read the shaper's defaults.
            rich_text: std::sync::Arc::new(crate::text::rich::RichTextStyleSheet::empty()),
        }
    }

    /// Construct a theme from explicit fields. Most callers should
    /// start with `Theme::default()` and modify what they need.
    #[inline]
    pub fn new() -> Self {
        Theme::default()
    }

    /// Swap `paper` and `ink` in the palette. Every element that
    /// references them (chrome, grids, text) inverts in one
    /// operation.
    pub fn invert(mut self) -> Self {
        std::mem::swap(&mut self.palette.paper, &mut self.palette.ink);
        self
    }

    /// Replace the palette wholesale. Element references re-resolve
    /// at next render.
    pub fn with_palette(mut self, palette: Palette) -> Self {
        self.palette = palette;
        self
    }

    /// Replace the locale tag. Read by locale-aware label
    /// formatters; the built-in formatting does not consult it.
    pub fn with_locale(mut self, locale: Locale) -> Self {
        self.locale = locale;
        self
    }

    /// Register a named legend variant. A `Legend` can opt into the
    /// variant via `Legend::theme_variant("name")`.
    pub fn with_legend_variant(
        mut self,
        name: impl Into<String>,
        variant: super::legend::LegendTheme,
    ) -> Self {
        self.plot.legend_variants.insert(name.into(), variant);
        self
    }

    /// Apply a [`ThemePart`] override onto self, returning a new
    /// `Theme`. Fields the part states win — merged per field, per
    /// slot, per palette entry — and fields it leaves unset keep
    /// `self`'s value.
    pub fn merge(&self, part: &ThemePart) -> Theme {
        let mut out = self.clone();
        part.apply(&mut out);
        out
    }

    /// Resolve the axis chrome for `(channel, side)`, continuing the
    /// text cascade into this theme's root `text` element. Chrome
    /// should reach for this rather than `theme.plot.axis.resolve`, so
    /// a figure-wide font reaches axis titles and tick labels.
    pub fn resolved_axis(&self, ch: u8, side: u8) -> crate::plot::theme::ResolvedAxis {
        self.plot
            .axis
            .resolve_with_root(ch, side, Some(&self.text), Some(&self.line))
    }
}

/// Sparse mirror of [`Theme`] — every field is optional, and set
/// fields merge at the finest granularity the theme expresses:
/// element slots per field, containers per slot, sub-themes per
/// geom / legend / region. Used for the overrides a plot, a table or
/// a composition's chrome applies on top of the composition's theme
/// at render time.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ThemePart {
    /// Optional palette override. Additive: each anchor overrides
    /// individually and named entries merge per entry over the
    /// theme's palette (a `None` definition removes the entry), so
    /// a part can add one named color without restating the ramp.
    pub palette: Option<PalettePart>,
    /// Optional root-text override — merged per field.
    pub text: Option<super::element::TextElementPart>,
    /// Optional root-line override — merged per field.
    pub line: Option<super::element::LineElementPart>,
    /// Optional root-rect override — merged per field.
    pub rect: Option<super::element::RectElementPart>,

    /// Optional title override.
    pub title: Option<Element<super::element::TextElementPart>>,
    /// Optional subtitle override.
    pub subtitle: Option<Element<super::element::TextElementPart>>,
    /// Optional caption override.
    pub caption: Option<Element<super::element::TextElementPart>>,
    /// Optional text-align-to override.
    pub text_align_to: Option<AlignTo>,

    /// Optional background override.
    pub background: Option<Element<super::element::RectElementPart>>,
    /// Optional patch-margin override — merged per side over the
    /// theme's margin.
    pub margin: Option<MarginPart>,
    /// Optional patch-padding override — merged per side over the
    /// theme's padding.
    pub padding: Option<MarginPart>,

    /// Optional plot-chrome override — applied slot-by-slot and
    /// field-by-field, so only what the part states changes.
    pub plot: Option<super::plot::PlotThemePart>,
    /// Optional table override — applied slot-by-slot and
    /// field-by-field, so only what the part states changes.
    pub table: Option<super::table::TableThemePart>,

    /// Optional locale override.
    pub locale: Option<Locale>,
    /// Optional rich-text style-sheet override: a base choice plus
    /// per-selector overlays. Chrome slots and text geoms that opt
    /// into markdown resolve their selectors through the sheet.
    pub rich_text: Option<crate::text::rich::RichTextSheetPart>,
}

use super::element::ElementPartOf as _;

impl ThemePart {
    /// True when the part states nothing.
    pub fn is_empty(&self) -> bool {
        self == &ThemePart::default()
    }

    /// Apply this override in place onto `theme`. Set fields on
    /// `self` win; unset fields leave `theme` untouched.
    pub fn apply(&self, theme: &mut Theme) {
        if let Some(ref palette_part) = self.palette {
            palette_part.apply(&mut theme.palette);
        }
        if let Some(ref part) = self.text {
            part.apply_to(&mut theme.text);
        }
        if let Some(ref part) = self.line {
            part.apply_to(&mut theme.line);
        }
        if let Some(ref part) = self.rect {
            part.apply_to(&mut theme.rect);
        }
        if let Some(ref part) = self.title {
            super::element::apply_slot(&mut theme.title, part);
        }
        if let Some(ref part) = self.subtitle {
            super::element::apply_slot(&mut theme.subtitle, part);
        }
        if let Some(ref part) = self.caption {
            super::element::apply_slot(&mut theme.caption, part);
        }
        if let Some(v) = self.text_align_to {
            theme.text_align_to = v;
        }
        if let Some(ref part) = self.background {
            super::element::apply_slot(&mut theme.background, part);
        }
        if let Some(ref margin) = self.margin {
            theme.margin = margin.collapse(theme.margin);
        }
        if let Some(ref padding) = self.padding {
            theme.padding = padding.collapse(theme.padding);
        }
        if let Some(v) = self.locale.clone() {
            theme.locale = v;
        }
        if let Some(ref part) = self.rich_text {
            part.apply_to(std::sync::Arc::make_mut(&mut theme.rich_text));
        }
        if let Some(ref plot_part) = self.plot {
            plot_part.apply(&mut theme.plot);
        }
        if let Some(ref table_part) = self.table {
            table_part.apply(&mut theme.table);
        }
    }

    /// The part that means "`self` layered over `base`" — an
    /// `extends` chain of YAML parts, or stacked overrides. Every
    /// field composes at the granularity it applies: per slot, per
    /// field, per palette entry, per legend-variant name.
    pub fn merged_over(&self, base: &Self) -> Self {
        Self {
            palette: merge_palette(&self.palette, &base.palette),
            text: super::element::merge_part(&self.text, &base.text),
            line: super::element::merge_part(&self.line, &base.line),
            rect: super::element::merge_part(&self.rect, &base.rect),
            title: super::element::compose_opt_slot(&self.title, &base.title),
            subtitle: super::element::compose_opt_slot(&self.subtitle, &base.subtitle),
            caption: super::element::compose_opt_slot(&self.caption, &base.caption),
            text_align_to: self.text_align_to.or(base.text_align_to),
            background: super::element::compose_opt_slot(&self.background, &base.background),
            margin: super::element::merge_margin_part(&self.margin, &base.margin),
            padding: super::element::merge_margin_part(&self.padding, &base.padding),
            plot: super::element::merge_part(&self.plot, &base.plot),
            table: super::element::merge_part(&self.table, &base.table),
            locale: self.locale.clone().or_else(|| base.locale.clone()),
            rich_text: merge_rich(&self.rich_text, &base.rich_text),
        }
    }
}

/// Compose two optional palette overrides, `own` over `base`.
fn merge_palette(own: &Option<PalettePart>, base: &Option<PalettePart>) -> Option<PalettePart> {
    match (own, base) {
        (None, b) => b.clone(),
        (Some(o), Some(b)) => Some(o.merged_over(b)),
        (Some(o), None) => Some(o.clone()),
    }
}

/// Compose two optional rich-sheet overrides, `own` over `base`.
fn merge_rich(
    own: &Option<crate::text::rich::RichTextSheetPart>,
    base: &Option<crate::text::rich::RichTextSheetPart>,
) -> Option<crate::text::rich::RichTextSheetPart> {
    match (own, base) {
        (None, b) => b.clone(),
        (Some(o), Some(b)) => Some(o.merged_over(b)),
        (Some(o), None) => Some(o.clone()),
    }
}

/// `Arc<Theme>` is the standard shape for the orchestrator's
/// theme handle — cheap clone, read-only at draw time.
pub type SharedTheme = Arc<Theme>;
