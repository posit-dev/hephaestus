//! Codec for the theme tree and the text-style vocabulary.
//!
//! This is the widest section of the document — around 180 leaf fields
//! across 30-odd types — and almost all of it is plain data with public
//! fields, so nearly every impl here is one [`impl_codec`] line.
//! `Theme` derives `Clone` and `PartialEq`, which is itself proof that
//! nothing in the tree is a closure or a trait object.
//!
//! A theme is written in full rather than as a diff against a named
//! builtin. Computing that diff needs the same field-by-field walk as
//! writing the fields does, so it would be more code for a few hundred
//! bytes — every unset slot already costs one byte as a `None` or an
//! `Element::Inherit` tag.
//!
//! The one field that isn't plain data is [`Theme::rich_text`], an
//! `Arc<RichTextStyleSheet>` whose *pointer* is what
//! [`RichShapeCache`](crate::text::rich::RichShapeCache) keys on. It
//! goes through the intern table, so a document with one logical sheet
//! rebuilds one `Arc` — see [`super::intern`].

use super::codec::impl_codec;
#[cfg(feature = "document-read")]
use super::codec::{Decode, Reader};
#[cfg(feature = "document-write")]
use super::codec::{Encode, Writer};
#[cfg(feature = "document-read")]
use super::DocumentError;
use std::collections::HashMap;

use crate::brush::Sampling;
use crate::plot::geom::ImageFit;
use crate::plot::theme::legend::Direction as LegendDirection;
use crate::plot::theme::Palette;
use crate::plot::theme::{
    AlignTo, AxisTheme, BarTheme, Element, FontFamily, FontFeature, FontSpec, FontStyle,
    FontVariation, FontWeight, FontWidth, GeomTheme, ImageDefaults, KeyTheme, LegendTheme,
    LineDefaults, LineElement, PerAxis, PerChannel, PointDefaults, RectElement, Rotation,
    ShapeDefaults, Sided, TextDefaults, TextElement, TextFitDefaults, Theme, ThemePart,
    TitleLocation,
};
use crate::scales::locale::Locale;
use crate::style_vocab::{Length, Margin};
use crate::text::rich::style::Direction as RichDirection;
use crate::text::rich::{
    FieldSet, LengthSpec, LineHeightSpec, RichMargin, RichTextStyleSheet, StyleDelta, StyleField,
};
use crate::text::{
    FontFamilyEntry, FontFeatureSetting, FontStyleKind, FontVariationSetting, GenericFamilyKind,
    LineHeight, TextStyle,
};

// ─── Cascade wrappers ────────────────────────────────────────────────────────

impl_codec! {
    enum Element<T> {
        0 => Inherit,
        1 => Blank,
        2 => Set(v),
    }

    record PerChannel<T> { all, by_channel }
    record Sided<T> { all, by_channel, by_channel_side }
}

// ─── Fonts ───────────────────────────────────────────────────────────────────

impl_codec! {
    enum FontFamily {
        0 => Named(names),
        1 => Serif,
        2 => SansSerif,
        3 => Mono,
        4 => Cursive,
        5 => Fantasy,
        6 => SystemUi,
    }

    newtype FontWeight;

    enum FontWidth {
        0 => UltraCondensed,
        1 => ExtraCondensed,
        2 => Condensed,
        3 => SemiCondensed,
        4 => Normal,
        5 => SemiExpanded,
        6 => Expanded,
        7 => ExtraExpanded,
        8 => UltraExpanded,
    }

    enum FontStyle {
        0 => Normal,
        1 => Italic,
        2 => Oblique(degrees),
    }

    struct FontFeature { tag, value }
    struct FontVariation { tag, value }
    record FontSpec { family, weight, width, style, features, variations }
}

// ─── Elements ────────────────────────────────────────────────────────────────

impl_codec! {
    enum AlignTo {
        0 => Panel,
        1 => Plot,
    }

    enum Rotation {
        0 => Degrees(deg),
        1 => Along,
        2 => Across,
    }

    record TextElement {
        font,
        color,
        size_pt,
        align,
        valign,
        angle,
        lineheight,
        tracking,
        underline,
        strikethrough,
        margin,
        text_stroke,
        text_linewidth_pt,
        markdown,
    }

    record LineElement { color, linewidth_pt, linetype, cap, join }
    record RectElement { fill, color, linewidth_pt, linetype, corner_radius }
}

// ─── Axis ────────────────────────────────────────────────────────────────────

impl_codec! {
    enum TitleLocation {
        0 => Outside,
        1 => Inside,
    }

    record AxisTheme {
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
    }

    record PerAxis { all, by_channel, by_channel_side }
}

// ─── Legend ──────────────────────────────────────────────────────────────────

impl_codec! {
    enum LegendDirection {
        0 => Auto,
        1 => Horizontal,
        2 => Vertical,
    }

    record KeyTheme { frame, width, height, spacing }
    record BarTheme { length, width, frame }
    record LegendTheme { background, title, margin, padding, direction, axis, key, bar }
}

// ─── Geom defaults ───────────────────────────────────────────────────────────

impl_codec! {
    enum ImageFit {
        0 => Stretch,
        1 => Contain,
        2 => Cover,
    }

    enum Sampling {
        0 => Nearest,
        1 => Bilinear,
    }

    record ImageDefaults { anchor_x, anchor_y, fit, sampling, opacity }

    record PointDefaults { size_pt, shape, fill, stroke, stroke_width_pt }
    record LineDefaults { stroke, linewidth_pt, cap, join }
    record ShapeDefaults { fill, stroke, linewidth_pt, cap, join }

    record TextDefaults {
        size_pt,
        weight,
        fill,
        anchor_x,
        anchor_y,
        bg_fill,
        bg_stroke,
        bg_linewidth_pt,
        tracking,
        underline,
        strikethrough,
        text_stroke,
        text_linewidth_pt,
        markdown,
    }

    record TextFitDefaults {
        min_font_pt,
        max_font_pt,
        weight,
        fill,
        bg_fill,
        bg_stroke,
        bg_linewidth_pt,
        tracking,
        underline,
        strikethrough,
        text_stroke,
        text_linewidth_pt,
        markdown,
    }

    record GeomTheme {
        point,
        line,
        segment,
        polygon,
        rect,
        ellipse,
        wedge,
        bspline,
        ribbon,
        ribbon_bspline,
        text,
        text_fit,
        text_path,
        image,
        marker_outline_pt,
    }
}

// ─── Text styles ─────────────────────────────────────────────────────────────

impl_codec! {
    enum GenericFamilyKind {
        0 => Serif,
        1 => SansSerif,
        2 => Mono,
        3 => Cursive,
        4 => Fantasy,
        5 => SystemUi,
    }

    enum FontFamilyEntry {
        0 => Named(name),
        1 => Generic(kind),
    }

    enum FontStyleKind {
        0 => Normal,
        1 => Italic,
        2 => Oblique(degrees),
    }

    struct FontFeatureSetting { tag, value }
    struct FontVariationSetting { tag, value }

    enum LineHeight {
        0 => Relative(factor),
        1 => Absolute(pt),
    }

    record TextStyle {
        size_pt,
        families,
        weight,
        width,
        style,
        line_height,
        tracking,
        underline,
        strikethrough,
        features,
        variations,
    }
}

// ─── Rich text ───────────────────────────────────────────────────────────────

impl_codec! {
    enum LengthSpec {
        0 => Pt(v),
        1 => Relative(v),
        2 => Em(v),
        3 => Rem(v),
    }

    enum LineHeightSpec {
        0 => Mult(v),
        1 => Relative(v),
        2 => Pt(v),
    }

    struct RichMargin { top, right, bottom, left }

    enum RichDirection {
        0 => Auto,
        1 => Ltr,
        2 => Rtl,
    }

    enum StyleField {
        0 => Family,
        1 => Weight,
        2 => Italic,
        3 => Width,
        4 => Size,
        5 => Color,
        6 => Tracking,
        7 => Underline,
        8 => Strikethrough,
        9 => Baseline,
        10 => TextStroke,
        11 => TextStrokeWidth,
        12 => LineHeight,
        13 => Align,
        14 => Indent,
        15 => Hanging,
        16 => Margin,
        17 => Padding,
        18 => Background,
        19 => BorderColor,
        20 => BorderWidth,
        21 => BorderRadius,
        22 => Bullet,
    }

    record StyleDelta {
        family,
        weight,
        italic,
        width,
        size,
        color,
        tracking,
        underline,
        strikethrough,
        baseline,
        text_stroke,
        text_stroke_width,
        features,
        lineheight,
        align,
        text_direction,
        indent,
        hanging,
        margin,
        padding,
        background,
        border_color,
        border_width,
        border_radius,
        border_type,
        bullet,
        skip_inherit,
    }
}

// `FieldSet` is a `u32` bitset whose bit positions are the declaration
// order of `StyleField`. Writing the raw word would freeze that order
// into the file format; writing the members lets `StyleField` gain a
// variant without reinterpreting documents already written.
#[cfg(feature = "document-write")]
impl Encode for FieldSet {
    fn encode(&self, w: &mut Writer) {
        let members: Vec<StyleField> = StyleField::ALL
            .iter()
            .copied()
            .filter(|f| self.contains(*f))
            .collect();
        members.encode(w);
    }
}

#[cfg(feature = "document-read")]
impl Decode for FieldSet {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DocumentError> {
        Ok(FieldSet::of(&Vec::<StyleField>::decode(r)?))
    }
}

/// Write a style sheet's contents, for the table chunk that owns them.
///
/// A free function rather than an `Encode` impl: `RichTextStyleSheet`
/// deliberately has none, so that `Arc<RichTextStyleSheet>` can have an
/// interning impl without overlapping a blanket one.
#[cfg(feature = "document-write")]
pub(crate) fn encode_sheet(sheet: &RichTextStyleSheet, w: &mut Writer) {
    super::codec::write_record(w, |w| {
        let mut entries: Vec<(&str, &StyleDelta)> = sheet.iter().collect();
        entries.sort_unstable_by_key(|(name, _)| *name);
        w.varint(entries.len() as u64);
        for (name, delta) in entries {
            name.encode(w);
            delta.encode(w);
        }
    });
}

/// Read a style sheet's contents. See [`encode_sheet`].
#[cfg(feature = "document-read")]
pub(crate) fn decode_sheet(r: &mut Reader<'_>) -> Result<RichTextStyleSheet, DocumentError> {
    super::codec::read_record(r, "RichTextStyleSheet", |r| {
        let n = r.count()?;
        let mut sheet = RichTextStyleSheet::empty();
        for _ in 0..n {
            let name = String::decode(r)?;
            sheet.set(name, StyleDelta::decode(r)?);
        }
        Ok(sheet)
    })
}

#[cfg(feature = "document-write")]
impl Encode for std::sync::Arc<RichTextStyleSheet> {
    fn encode(&self, w: &mut Writer) {
        let index = w.tables().sheet(self);
        w.varint(u64::from(index));
    }
}

#[cfg(feature = "document-read")]
impl Decode for std::sync::Arc<RichTextStyleSheet> {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DocumentError> {
        let index = u32::decode(r)?;
        r.tables().sheet(index).ok_or(DocumentError::Invalid {
            what: "style sheet reference",
            why: format!("index {index} is past the end of the style-sheet table"),
        })
    }
}

// ─── Theme ───────────────────────────────────────────────────────────────────

impl_codec! {
    record ThemeWire {
        palette,
        text,
        line,
        rect,
        plot_title,
        plot_subtitle,
        plot_caption,
        plot_text_align_to,
        plot_background,
        plot_margin,
        plot_padding,
        panel_background,
        panel_border,
        panel_grid_major,
        panel_grid_minor,
        axis,
        legend,
        legend_variants,
        legend_spacing,
        legend_gap,
        strip_background,
        strip_text,
        strip_padding,
        geom,
        locale,
        rich_text,
    }

    record ThemePartWire {
        palette,
        text,
        line,
        rect,
        plot_title,
        plot_subtitle,
        plot_caption,
        plot_text_align_to,
        plot_background,
        plot_margin,
        plot_padding,
        panel_background,
        panel_border,
        panel_grid_major,
        panel_grid_minor,
        axis,
        legend,
        legend_variants,
        legend_spacing,
        legend_gap,
        strip_background,
        strip_text,
        strip_padding,
        geom,
        locale,
        rich_text,
    }
}

// ─── Theme / ThemePart ───────────────────────────────────────────────────────
//
// `panel_border` merged into `panel_background`: the one rect element
// supplies both draw passes (fill beneath the grid lines, stroke over
// them). The document format keeps the old field so documents written
// before the merge still read — and documents written after it still
// draw their outline in older builds:
//
// - A writer derives the slot from the background's stroke fields:
//   `Blank` when no border would draw, a stroke-only `Set` otherwise.
//   (A border the background leaves to the cascade — `linewidth_pt`
//   `None` — is stated explicitly by the draw pass's affirmative-width
//   rule, so the placeholder's `Blank` never hides one.)
// - A reader folds the slot back into the background: the border's
//   stroke fields (`color`, `linewidth_pt`, `linetype`) win where set,
//   `Blank` forces the linewidth to 0 (the old "no border"), and
//   `Inherit` leaves the background untouched. Fill and corner radius
//   always stay with the background — the old border pass read its
//   radius from there too.
//
// `ThemeWire` / `ThemePartWire` exist to hold that field layout; they
// are the format, and their field order must not change.

/// `Theme` as the document format lays it out: the current tree plus
/// the retired `panel_border` slot. Field order is the format.
#[derive(Clone)]
struct ThemeWire {
    palette: Palette,
    text: TextElement,
    line: LineElement,
    rect: RectElement,
    plot_title: Element<TextElement>,
    plot_subtitle: Element<TextElement>,
    plot_caption: Element<TextElement>,
    plot_text_align_to: AlignTo,
    plot_background: Element<RectElement>,
    plot_margin: Margin,
    plot_padding: Margin,
    panel_background: Element<RectElement>,
    panel_border: Element<RectElement>,
    panel_grid_major: PerChannel<LineElement>,
    panel_grid_minor: PerChannel<LineElement>,
    axis: PerAxis,
    legend: LegendTheme,
    legend_variants: HashMap<String, LegendTheme>,
    legend_spacing: Length,
    legend_gap: Length,
    strip_background: Sided<RectElement>,
    strip_text: Sided<TextElement>,
    strip_padding: Margin,
    geom: GeomTheme,
    locale: Locale,
    rich_text: std::sync::Arc<RichTextStyleSheet>,
}

/// `ThemePart` as the document format lays it out — see [`ThemeWire`].
#[derive(Clone)]
struct ThemePartWire {
    palette: Option<Palette>,
    text: Option<TextElement>,
    line: Option<LineElement>,
    rect: Option<RectElement>,
    plot_title: Option<Element<TextElement>>,
    plot_subtitle: Option<Element<TextElement>>,
    plot_caption: Option<Element<TextElement>>,
    plot_text_align_to: Option<AlignTo>,
    plot_background: Option<Element<RectElement>>,
    plot_margin: Option<Margin>,
    plot_padding: Option<Margin>,
    panel_background: Option<Element<RectElement>>,
    panel_border: Option<Element<RectElement>>,
    panel_grid_major: Option<PerChannel<LineElement>>,
    panel_grid_minor: Option<PerChannel<LineElement>>,
    axis: Option<PerAxis>,
    legend: Option<LegendTheme>,
    legend_variants: HashMap<String, LegendTheme>,
    legend_spacing: Option<Length>,
    legend_gap: Option<Length>,
    strip_background: Option<Sided<RectElement>>,
    strip_text: Option<Sided<TextElement>>,
    strip_padding: Option<Margin>,
    geom: Option<GeomTheme>,
    locale: Option<Locale>,
    rich_text: Option<std::sync::Arc<RichTextStyleSheet>>,
}

/// What a writer puts in the `panel_border` slot: `Blank` when the
/// background draws no outline, a stroke-only copy otherwise, so a
/// pre-merge reader strokes the same outline the merged element would.
#[cfg(feature = "document-write")]
fn panel_border_placeholder(background: &Element<RectElement>) -> Element<RectElement> {
    match background {
        Element::Set(r) if r.linewidth_pt.is_some_and(|l| l.resolve(1.0) > 0.0) => {
            Element::Set(RectElement {
                color: r.color.clone(),
                linewidth_pt: r.linewidth_pt,
                linetype: r.linetype.clone(),
                ..RectElement::default()
            })
        }
        _ => Element::Blank,
    }
}

/// Fold a document's `panel_border` slot back into its
/// `panel_background`. See the section comment for the rule.
#[cfg(feature = "document-read")]
fn migrate_panel_border(
    background: Element<RectElement>,
    border: Element<RectElement>,
) -> Element<RectElement> {
    match border {
        Element::Inherit => background,
        Element::Blank => match background {
            Element::Set(mut r) => {
                r.linewidth_pt = Some(Length::Abs(0.0));
                Element::Set(r)
            }
            // `Inherit` keeps its fill semantics through the element
            // chain; the width override materializes the "no border".
            Element::Inherit => Element::Set(RectElement {
                linewidth_pt: Some(Length::Abs(0.0)),
                ..RectElement::default()
            }),
            Element::Blank => Element::Blank,
        },
        Element::Set(b) => {
            let mut r = match background {
                Element::Set(r) => r,
                _ => RectElement::default(),
            };
            if b.color.is_some() {
                r.color = b.color;
            }
            if b.linewidth_pt.is_some() {
                r.linewidth_pt = b.linewidth_pt;
            }
            if b.linetype.is_some() {
                r.linetype = b.linetype;
            }
            Element::Set(r)
        }
    }
}

/// Part-level form of [`migrate_panel_border`]: `None` means the part
/// had no opinion, and a present border materializes the merge.
#[cfg(feature = "document-read")]
fn migrate_panel_border_part(
    background: Option<Element<RectElement>>,
    border: Option<Element<RectElement>>,
) -> Option<Element<RectElement>> {
    let border = border?;
    Some(migrate_panel_border(
        background.unwrap_or(Element::Inherit),
        border,
    ))
}

#[cfg(feature = "document-write")]
impl From<&Theme> for ThemeWire {
    fn from(t: &Theme) -> Self {
        Self {
            palette: t.palette,
            text: t.text.clone(),
            line: t.line.clone(),
            rect: t.rect.clone(),
            plot_title: t.plot_title.clone(),
            plot_subtitle: t.plot_subtitle.clone(),
            plot_caption: t.plot_caption.clone(),
            plot_text_align_to: t.plot_text_align_to,
            plot_background: t.plot_background.clone(),
            plot_margin: t.plot_margin,
            plot_padding: t.plot_padding,
            panel_background: t.panel_background.clone(),
            panel_border: panel_border_placeholder(&t.panel_background),
            panel_grid_major: t.panel_grid_major.clone(),
            panel_grid_minor: t.panel_grid_minor.clone(),
            axis: t.axis.clone(),
            legend: t.legend.clone(),
            legend_variants: t.legend_variants.clone(),
            legend_spacing: t.legend_spacing,
            legend_gap: t.legend_gap,
            strip_background: t.strip_background.clone(),
            strip_text: t.strip_text.clone(),
            strip_padding: t.strip_padding,
            geom: t.geom.clone(),
            locale: t.locale.clone(),
            rich_text: t.rich_text.clone(),
        }
    }
}

#[cfg(feature = "document-read")]
impl From<ThemeWire> for Theme {
    fn from(w: ThemeWire) -> Self {
        Self {
            palette: w.palette,
            text: w.text,
            line: w.line,
            rect: w.rect,
            plot_title: w.plot_title,
            plot_subtitle: w.plot_subtitle,
            plot_caption: w.plot_caption,
            plot_text_align_to: w.plot_text_align_to,
            plot_background: w.plot_background,
            plot_margin: w.plot_margin,
            plot_padding: w.plot_padding,
            panel_background: migrate_panel_border(w.panel_background, w.panel_border),
            panel_grid_major: w.panel_grid_major,
            panel_grid_minor: w.panel_grid_minor,
            axis: w.axis,
            legend: w.legend,
            legend_variants: w.legend_variants,
            legend_spacing: w.legend_spacing,
            legend_gap: w.legend_gap,
            strip_background: w.strip_background,
            strip_text: w.strip_text,
            strip_padding: w.strip_padding,
            geom: w.geom,
            locale: w.locale,
            rich_text: w.rich_text,
        }
    }
}

#[cfg(feature = "document-write")]
impl From<&ThemePart> for ThemePartWire {
    fn from(p: &ThemePart) -> Self {
        Self {
            palette: p.palette,
            text: p.text.clone(),
            line: p.line.clone(),
            rect: p.rect.clone(),
            plot_title: p.plot_title.clone(),
            plot_subtitle: p.plot_subtitle.clone(),
            plot_caption: p.plot_caption.clone(),
            plot_text_align_to: p.plot_text_align_to,
            plot_background: p.plot_background.clone(),
            plot_margin: p.plot_margin,
            plot_padding: p.plot_padding,
            panel_background: p.panel_background.clone(),
            panel_border: p.panel_background.as_ref().map(panel_border_placeholder),
            panel_grid_major: p.panel_grid_major.clone(),
            panel_grid_minor: p.panel_grid_minor.clone(),
            axis: p.axis.clone(),
            legend: p.legend.clone(),
            legend_variants: p.legend_variants.clone(),
            legend_spacing: p.legend_spacing,
            legend_gap: p.legend_gap,
            strip_background: p.strip_background.clone(),
            strip_text: p.strip_text.clone(),
            strip_padding: p.strip_padding,
            geom: p.geom.clone(),
            locale: p.locale.clone(),
            rich_text: p.rich_text.clone(),
        }
    }
}

#[cfg(feature = "document-read")]
impl From<ThemePartWire> for ThemePart {
    fn from(w: ThemePartWire) -> Self {
        Self {
            palette: w.palette,
            text: w.text,
            line: w.line,
            rect: w.rect,
            plot_title: w.plot_title,
            plot_subtitle: w.plot_subtitle,
            plot_caption: w.plot_caption,
            plot_text_align_to: w.plot_text_align_to,
            plot_background: w.plot_background,
            plot_margin: w.plot_margin,
            plot_padding: w.plot_padding,
            panel_background: migrate_panel_border_part(w.panel_background, w.panel_border),
            panel_grid_major: w.panel_grid_major,
            panel_grid_minor: w.panel_grid_minor,
            axis: w.axis,
            legend: w.legend,
            legend_variants: w.legend_variants,
            legend_spacing: w.legend_spacing,
            legend_gap: w.legend_gap,
            strip_background: w.strip_background,
            strip_text: w.strip_text,
            strip_padding: w.strip_padding,
            geom: w.geom,
            locale: w.locale,
            rich_text: w.rich_text,
        }
    }
}

#[cfg(feature = "document-write")]
impl Encode for Theme {
    fn encode(&self, w: &mut Writer) {
        ThemeWire::from(self).encode(w);
    }
}

#[cfg(feature = "document-read")]
impl Decode for Theme {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DocumentError> {
        ThemeWire::decode(r).map(Theme::from)
    }
}

#[cfg(feature = "document-write")]
impl Encode for ThemePart {
    fn encode(&self, w: &mut Writer) {
        ThemePartWire::from(self).encode(w);
    }
}

#[cfg(feature = "document-read")]
impl Decode for ThemePart {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DocumentError> {
        ThemePartWire::decode(r).map(ThemePart::from)
    }
}

#[cfg(all(test, feature = "document-read", feature = "document-write"))]
mod tests {
    use super::super::codec::test_support::{assert_roundtrip, roundtrip};
    use super::*;
    use crate::color::rgba;
    use crate::style_vocab::{HAlign, Length, Margin, ThemeColor, VAlign};

    /// `Theme` derives `PartialEq` over its whole tree, so equality after
    /// a round trip covers every one of its ~180 leaf fields at once.
    /// Running it across all six builtins exercises very different
    /// combinations of `Element::Set` / `Inherit` / `Blank`.
    #[test]
    fn every_builtin_theme_round_trips_exactly() {
        let themes = [
            ("default", Theme::default()),
            ("dark", Theme::dark()),
            ("minimal", Theme::minimal()),
            ("classic", Theme::classic()),
            ("bw", Theme::bw()),
            ("void", Theme::void()),
        ];
        for (name, theme) in themes {
            let out = roundtrip(&theme);
            assert_eq!(out, theme, "{name} theme did not survive the round trip");
        }
    }

    /// The sheet is interned, so a theme rebuilt from a document holds
    /// one `Arc` per logical sheet. That identity is what
    /// `RichShapeCache` keys on — a fresh `Arc` per label would miss the
    /// cache on every frame.
    #[test]
    fn two_themes_sharing_a_sheet_still_share_it_after_a_round_trip() {
        let base = Theme::default();
        let pair = vec![base.clone(), base.clone()];
        let out = roundtrip(&pair);
        assert!(std::sync::Arc::ptr_eq(&out[0].rich_text, &out[1].rich_text));
    }

    #[test]
    fn a_theme_with_overrides_round_trips() {
        let mut theme = Theme::default();
        theme.palette.accent = rgba(0.9, 0.1, 0.2, 1.0);
        theme.plot_title = Element::Set(TextElement {
            size_pt: Some(Length::Abs(18.0)),
            align: Some(HAlign::Center),
            valign: Some(VAlign::Top),
            angle: Some(Rotation::Degrees(0.0)),
            underline: Some(true),
            markdown: Some(true),
            margin: Some(Margin::all(Length::Abs(4.0))),
            ..TextElement::default()
        });
        theme.plot_background = Element::Blank;
        theme.legend_variants.insert(
            "compact".to_string(),
            LegendTheme {
                direction: LegendDirection::Horizontal,
                ..LegendTheme::default()
            },
        );
        theme.geom.point.shape = std::sync::Arc::from("diamond");
        theme.locale = crate::scales::locale::Locale::DE_DE;

        assert_eq!(roundtrip(&theme), theme);
    }

    #[test]
    fn a_sparse_theme_part_round_trips() {
        let part = ThemePart {
            plot_title: Some(Element::Blank),
            legend_gap: Some(Length::Rel(2.0)),
            ..ThemePart::default()
        };
        assert_eq!(roundtrip(&part), part);
    }

    #[test]
    fn an_empty_theme_part_round_trips() {
        assert_eq!(roundtrip(&ThemePart::default()), ThemePart::default());
    }

    /// A bordered panel writes its stroke into the retired
    /// `panel_border` slot and reads back identically.
    #[test]
    fn a_bordered_panel_round_trips() {
        let mut theme = Theme::default();
        if let Element::Set(bg) = &mut theme.panel_background {
            bg.color = Some(ThemeColor::Accent);
            bg.linewidth_pt = Some(Length::Abs(1.5));
        }
        assert_eq!(roundtrip(&theme), theme);
    }

    /// The pre-merge format's separate border element folds into the
    /// background on read: its stroke fields win, `Blank` forces the
    /// width to 0, `Inherit` leaves the background untouched.
    #[test]
    fn a_retired_panel_border_migrates_into_the_background() {
        let base = || match Theme::default().panel_background {
            Element::Set(r) => r,
            _ => unreachable!("the default panel background is Set"),
        };
        let border = || {
            Element::Set(RectElement {
                color: Some(ThemeColor::Accent),
                linewidth_pt: Some(Length::Abs(2.0)),
                ..RectElement::default()
            })
        };

        // A set border supplies the stroke; the fill stays.
        let merged = migrate_panel_border(Element::Set(base()), border());
        let Element::Set(r) = merged else {
            panic!("a Set background stays Set")
        };
        assert_eq!(r.color, Some(ThemeColor::Accent));
        assert_eq!(r.linewidth_pt, Some(Length::Abs(2.0)));
        assert!(r.fill.is_some());

        // Blank forces no border; Inherit changes nothing.
        let Element::Set(r) = migrate_panel_border(Element::Set(base()), Element::Blank) else {
            panic!("a Set background stays Set")
        };
        assert_eq!(r.linewidth_pt, Some(Length::Abs(0.0)));
        let bg = Element::Set(base());
        assert_eq!(migrate_panel_border(bg.clone(), Element::Inherit), bg);

        // A blank background with a set border becomes stroke-only.
        let Element::Set(r) = migrate_panel_border(Element::Blank, border()) else {
            panic!("a border materializes the element")
        };
        assert!(r.fill.is_none());
        assert_eq!(r.linewidth_pt, Some(Length::Abs(2.0)));
    }

    #[test]
    fn the_cascade_wrappers_round_trip_through_every_slot() {
        assert_roundtrip(Element::<LineElement>::Inherit);
        assert_roundtrip(Element::<LineElement>::Blank);
        assert_roundtrip(Element::Set(LineElement {
            linewidth_pt: Some(Length::Abs(2.0)),
            ..LineElement::default()
        }));
        assert_roundtrip(PerChannel::<LineElement>::default());
        assert_roundtrip(Sided::<RectElement>::default());
    }

    #[test]
    fn font_descriptors_round_trip() {
        assert_roundtrip(FontSpec {
            family: Some(FontFamily::Named(vec!["Inter".into(), "Helvetica".into()])),
            weight: Some(FontWeight(600)),
            width: Some(FontWidth::SemiCondensed),
            style: Some(FontStyle::Oblique(12.5)),
            features: vec![FontFeature {
                tag: *b"liga",
                value: 1,
            }],
            variations: vec![FontVariation {
                tag: *b"wght",
                value: 600.0,
            }],
        });
        for f in [
            FontFamily::Serif,
            FontFamily::SansSerif,
            FontFamily::Mono,
            FontFamily::Cursive,
            FontFamily::Fantasy,
            FontFamily::SystemUi,
        ] {
            assert_roundtrip(f);
        }
    }

    #[test]
    fn text_styles_round_trip() {
        assert_roundtrip(TextStyle {
            size_pt: 11.5,
            families: vec![
                FontFamilyEntry::Named("Inter".into()),
                FontFamilyEntry::Generic(GenericFamilyKind::SansSerif),
            ],
            weight: 700,
            width: 0.875,
            style: FontStyleKind::Italic,
            line_height: LineHeight::Absolute(14.0),
            tracking: 0.25,
            underline: true,
            strikethrough: false,
            features: vec![FontFeatureSetting {
                tag: *b"tnum",
                value: 1,
            }],
            variations: vec![FontVariationSetting {
                tag: *b"slnt",
                value: -8.0,
            }],
        });
    }

    // ── Rich text ──

    #[test]
    fn a_field_set_round_trips_its_members() {
        let set = FieldSet::of(&[StyleField::Size, StyleField::Baseline, StyleField::Bullet]);
        let out = roundtrip(&set);
        assert_eq!(out, set);
        assert!(out.contains(StyleField::Size));
        assert!(out.contains(StyleField::Baseline));
        assert!(out.contains(StyleField::Bullet));
        assert!(!out.contains(StyleField::Weight));
    }

    #[test]
    fn an_empty_field_set_round_trips() {
        assert!(roundtrip(&FieldSet::NONE).is_empty());
    }

    /// A `FieldSet` holding every field, to catch a `StyleField` tag
    /// that collides with another.
    #[test]
    fn a_full_field_set_round_trips() {
        let set = FieldSet::of(&StyleField::ALL);
        let out = roundtrip(&set);
        for f in StyleField::ALL {
            assert!(out.contains(f), "{f:?} was lost");
        }
    }

    #[test]
    fn every_style_field_gets_a_distinct_tag() {
        let mut seen: Vec<Vec<u8>> = StyleField::ALL
            .iter()
            .map(|f| {
                let mut w = Writer::new();
                f.encode(&mut w);
                w.finish()
            })
            .collect();
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), StyleField::ALL.len());
    }

    #[test]
    fn a_style_delta_round_trips_every_kind_of_field() {
        let delta = StyleDelta {
            family: Some("Inter".to_string()),
            weight: Some(700),
            italic: Some(true),
            width: Some(0.9),
            size: Some(LengthSpec::Em(1.5)),
            color: Some(crate::style_vocab::ThemeColor::Accent),
            tracking: Some(20.0),
            underline: Some(false),
            strikethrough: Some(true),
            baseline: Some(LengthSpec::Rem(0.3)),
            text_stroke: Some(crate::style_vocab::ThemeColor::Ink),
            text_stroke_width: Some(LengthSpec::Pt(0.5)),
            features: Some(vec![FontFeatureSetting {
                tag: *b"kern",
                value: 1,
            }]),
            lineheight: Some(LineHeightSpec::Mult(1.4)),
            align: Some(HAlign::Justify),
            text_direction: Some(RichDirection::Rtl),
            indent: Some(LengthSpec::Pt(12.0)),
            hanging: Some(LengthSpec::Relative(0.5)),
            margin: Some(RichMargin {
                top: LengthSpec::Pt(1.0),
                right: LengthSpec::Em(2.0),
                bottom: LengthSpec::Rem(3.0),
                left: LengthSpec::Relative(4.0),
            }),
            padding: Some(RichMargin {
                top: LengthSpec::Pt(0.0),
                right: LengthSpec::Pt(0.0),
                bottom: LengthSpec::Pt(0.0),
                left: LengthSpec::Pt(0.0),
            }),
            background: Some(crate::style_vocab::ThemeColor::Paper),
            border_color: Some(crate::style_vocab::ThemeColor::Ink),
            border_width: Some(RichMargin {
                top: LengthSpec::Pt(1.0),
                right: LengthSpec::Pt(1.0),
                bottom: LengthSpec::Pt(1.0),
                left: LengthSpec::Pt(1.0),
            }),
            border_radius: Some(LengthSpec::Pt(3.0)),
            border_type: Some(crate::linetype::dashed()),
            bullet: Some(vec!["•".to_string(), "◦".to_string()]),
            skip_inherit: FieldSet::of(&[StyleField::Size]),
        };
        assert_eq!(roundtrip(&delta), delta);
    }

    #[test]
    fn an_empty_style_delta_round_trips() {
        assert_eq!(roundtrip(&StyleDelta::empty()), StyleDelta::empty());
    }

    /// The marquee-parity sheet has an entry for every reserved
    /// selector, so it exercises far more of `StyleDelta` than a
    /// hand-built one would.
    #[test]
    fn the_default_style_sheet_round_trips_selector_for_selector() {
        let sheet = RichTextStyleSheet::new();
        let mut w = Writer::new();
        super::encode_sheet(&sheet, &mut w);
        let bytes = w.finish();
        let mut r = Reader::new(&bytes);
        let out = super::decode_sheet(&mut r).expect("a well-formed sheet");
        assert!(r.is_empty());
        assert_eq!(out, sheet);
    }

    #[test]
    fn an_empty_style_sheet_round_trips() {
        let sheet = RichTextStyleSheet::empty();
        let mut w = Writer::new();
        super::encode_sheet(&sheet, &mut w);
        let bytes = w.finish();
        let mut r = Reader::new(&bytes);
        assert_eq!(super::decode_sheet(&mut r).expect("an empty sheet"), sheet);
    }

    #[test]
    fn a_sheet_index_past_the_table_is_rejected() {
        let mut w = Writer::new();
        w.varint(4);
        let bytes = w.finish();
        let mut r = Reader::new(&bytes);
        assert!(matches!(
            std::sync::Arc::<RichTextStyleSheet>::decode(&mut r),
            Err(DocumentError::Invalid {
                what: "style sheet reference",
                ..
            })
        ));
    }
}
