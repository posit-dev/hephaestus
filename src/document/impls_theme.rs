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
use crate::plot::theme::{
    AlignTo, Alternating, AxisTheme, BarTheme, Direction, Element, FontFeature, FontSpec,
    FontStyle, FontVariation, FontWeight, FontWidth, GeomTheme, KeyTheme, LegendTheme,
    LineDefaults, LineElement, LineStyle, PerAxis, PerChannel, PlotTheme, PlotThemePart,
    PointDefaults, RectElement, RegionRules, Rotation, ShapeDefaults, Sided, TableCellTheme,
    TableHeading, TableRules, TableTheme, TableThemePart, TextDefaults, TextElement, TextFontClear,
    Theme, ThemePart, TitleLocation,
};
use crate::plot::theme::{
    AlphaScaleDefaults, AlphaScaleDefaultsPart, ColorScaleDefaults, ColorScaleDefaultsPart,
    LinetypeScaleDefaults, LinetypeScaleDefaultsPart, LinewidthScaleDefaults,
    LinewidthScaleDefaultsPart, ScaleDefaults, ScaleDefaultsPart, ShapeScaleDefaults,
    ShapeScaleDefaultsPart, SizeScaleDefaults, SizeScaleDefaultsPart,
};
use crate::plot::theme::{
    AxisThemePart, BarThemePart, GeomThemePart, KeyThemePart, LegendThemePart, LineDefaultsPart,
    LineElementClear, LineElementPart, PerAxisPart, PointDefaultsPart, RectElementClear,
    RectElementPart, RegionRulesPart, ShapeDefaultsPart, TableCellThemePart, TableHeadingPart,
    TableRulesPart, TextDefaultsPart, TextElementClear, TextElementPart,
};
use crate::text::rich::style::Direction as RichDirection;
use crate::text::rich::{
    FieldSet, LengthSpec, LineHeightSpec, RichMargin, RichTextSheetBase, RichTextSheetPart,
    RichTextStyleSheet, StyleDelta, StyleField,
};
use crate::text::{FontFamilyEntry, GenericFamilyKind, LineHeight, TextStyle};

// ─── Cascade wrappers ────────────────────────────────────────────────────────

impl_codec! {
    enum Element<T> {
        0 => Inherit,
        1 => Blank,
        2 => Set(v),
    }

    record Sided<T> { all, by_channel, by_channel_side }
    record Alternating<T> { all, odd, even }
}

// `PerChannel<T>` is hand-rolled rather than macro-generated because
// `by_channel` widened from two slots to three after documents had
// shipped with the two-slot layout, and a fixed array's length lives
// in the type rather than on the wire. The record keeps the legacy
// prefix — `all`, then the first two slots — and appends the third
// slot as a trailing field, the codec's ordinary minor-bump
// mechanism: pre-widening documents decode their third slot as the
// empty override (`Element::Inherit`, exactly what the older writer
// meant), and pre-widening readers skip the tail.
#[cfg(feature = "document-write")]
impl<T: Encode> Encode for PerChannel<T> {
    fn encode(&self, w: &mut Writer) {
        let body = w.detached(|w| {
            self.all.encode(w);
            self.by_channel[0].encode(w);
            self.by_channel[1].encode(w);
            self.by_channel[2].encode(w);
        });
        w.bytes(&body);
    }
}

#[cfg(feature = "document-read")]
impl<T: Decode> Decode for PerChannel<T> {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DocumentError> {
        let len = r.count()?;
        let end = r.pos() + len;
        let out = PerChannel {
            all: Decode::decode(r)?,
            by_channel: [
                Decode::decode(r)?,
                Decode::decode(r)?,
                if r.pos() < end {
                    Decode::decode(r)?
                } else {
                    Element::Inherit
                },
            ],
        };
        r.skip_to(end, "PerChannel")?;
        Ok(out)
    }
}

// `PerAxis` / `PerAxisPart` carry the same widening one level down:
// `by_channel` grew a third slot and `by_channel_side` a third row.
// Both are hand-rolled over one pair of helpers, with the same layout
// rule as `PerChannel<T>` — the legacy prefix (`all`, two channel
// slots, two side rows) is byte-identical to what a pre-widening
// writer produced, and the third channel's slot and side row are
// appended as trailing fields. A pre-widening document decodes them
// as the empty theme (`Default`, matching `PerAxis::new`), and a
// pre-widening reader skips the tail.
#[cfg(feature = "document-write")]
fn encode_axis_cascade<T: Encode>(
    all: &T,
    by_channel: &[T; 3],
    by_channel_side: &[[T; 2]; 3],
    w: &mut Writer,
) {
    let body = w.detached(|w| {
        all.encode(w);
        by_channel[0].encode(w);
        by_channel[1].encode(w);
        by_channel_side[0].encode(w);
        by_channel_side[1].encode(w);
        by_channel[2].encode(w);
        by_channel_side[2].encode(w);
    });
    w.bytes(&body);
}

/// The decoded halves of an axis cascade record: `all`, the three
/// per-channel slots, and the three (channel, side) rows.
#[cfg(feature = "document-read")]
type AxisCascade<T> = (T, [T; 3], [[T; 2]; 3]);

/// Read an axis cascade record, tolerating the pre-widening layout
/// that ends after the second side row. `type_name` is reported by
/// [`Reader::skip_to`] when the record's length prefix is corrupt.
#[cfg(feature = "document-read")]
fn decode_axis_cascade<T: Decode + Default>(
    r: &mut Reader<'_>,
    type_name: &'static str,
) -> Result<AxisCascade<T>, DocumentError> {
    let len = r.count()?;
    let end = r.pos() + len;
    let all = T::decode(r)?;
    let c0 = T::decode(r)?;
    let c1 = T::decode(r)?;
    let s0 = <[T; 2]>::decode(r)?;
    let s1 = <[T; 2]>::decode(r)?;
    let (c2, s2) = if r.pos() < end {
        (T::decode(r)?, <[T; 2]>::decode(r)?)
    } else {
        (T::default(), [T::default(), T::default()])
    };
    r.skip_to(end, type_name)?;
    Ok((all, [c0, c1, c2], [s0, s1, s2]))
}

#[cfg(feature = "document-write")]
impl Encode for PerAxis {
    fn encode(&self, w: &mut Writer) {
        encode_axis_cascade(&self.all, &self.by_channel, &self.by_channel_side, w);
    }
}

#[cfg(feature = "document-read")]
impl Decode for PerAxis {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DocumentError> {
        let (all, by_channel, by_channel_side) = decode_axis_cascade(r, "PerAxis")?;
        Ok(PerAxis {
            all,
            by_channel,
            by_channel_side,
        })
    }
}

#[cfg(feature = "document-write")]
impl Encode for PerAxisPart {
    fn encode(&self, w: &mut Writer) {
        encode_axis_cascade(&self.all, &self.by_channel, &self.by_channel_side, w);
    }
}

#[cfg(feature = "document-read")]
impl Decode for PerAxisPart {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DocumentError> {
        let (all, by_channel, by_channel_side) = decode_axis_cascade(r, "PerAxisPart")?;
        Ok(PerAxisPart {
            all,
            by_channel,
            by_channel_side,
        })
    }
}

// ─── Fonts ───────────────────────────────────────────────────────────────────

impl_codec! {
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
        1 => Edge,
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
        .. filter
    }

    enum LineStyle {
        0 => Single,
        1 => Double,
    }

    // The trailing `filter` arrived with the minor-1 bump, after the
    // first documents were written: it sits behind `..` so a pre-filter
    // record, which ends early, still reads — unlike the per-side border
    // fields, which arrived with the major-3 bump and can rely on every
    // same-major document carrying them.
    record LineElement { color, linewidth_pt, linetype, cap, join, style, .. filter }
    record RectElement { fill, color, linewidth_pt, linetype, corner_radius, border_widths_pt, border_colors, border_linetypes, style, border_styles, .. filter }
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
        label_location,
    }
}

// ─── Legend ──────────────────────────────────────────────────────────────────

impl_codec! {
    enum Direction {
        0 => Auto,
        1 => Horizontal,
        2 => Vertical,
    }

    record KeyTheme { frame, width, height, spacing }
    record BarTheme { length, width, frame }
    record LegendTheme { background, title, margin, padding, direction, axis, key, bar }
}

// ─── Table ─────────────────────────────────────────────────────────

impl_codec! {
    record TableCellTheme { text, background, padding }
    record TableHeading { all, spanner, column_label, stub_head }
    record RegionRules { horizontal, vertical, frame }
    record TableRules { all, header, labels, stub, body, footer, row_group, summary, grand_summary }
    record TableTheme {
        title,
        subtitle,
        caption,
        heading,
        body,
        stub,
        rules,
        cell_padding,
        footnote,
        columns,
        row_group,
        summary,
        grand_summary,
        title_padding,
        subtitle_padding,
        caption_padding,
        footnote_padding,
        halign,
        valign,
        spanner_gap,
    }

    record TableThemePart {
        title,
        subtitle,
        caption,
        heading,
        body,
        stub,
        rules,
        cell_padding,
        footnote,
        columns,
        row_group,
        summary,
        grand_summary,
        title_padding,
        subtitle_padding,
        caption_padding,
        footnote_padding,
        halign,
        valign,
        spanner_gap,
    }
}

// ─── Geom defaults ───────────────────────────────────────────────────────────

impl_codec! {
    record PointDefaults { size_pt, shape, fill, stroke, stroke_width_pt, marker_outline_pt }
    record LineDefaults { stroke, linewidth_pt, cap, join }
    record ShapeDefaults { fill, stroke, linewidth_pt, cap, join }

    enum TextFontClear {
        0 => Font,
        1 => Family,
        2 => Weight,
        3 => Width,
        4 => Style,
    }

    record TextDefaults {
        size_pt,
        font,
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

    record GeomTheme { point, line, polygon, text }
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

    enum LineHeight {
        0 => Mult(factor),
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
        .. filter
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
    // ── Scale defaults: the sequences a range-less scale falls back to ──

    record ColorScaleDefaults { discrete, continuous }
    record ColorScaleDefaultsPart { discrete, continuous }
    record ShapeScaleDefaults { discrete, continuous }
    record ShapeScaleDefaultsPart { discrete, continuous }
    record LinetypeScaleDefaults { discrete, continuous }
    record LinetypeScaleDefaultsPart { discrete, continuous }
    record AlphaScaleDefaults { discrete, continuous }
    record AlphaScaleDefaultsPart { discrete, continuous }
    record SizeScaleDefaults { discrete, continuous }
    record SizeScaleDefaultsPart { discrete, continuous }
    record LinewidthScaleDefaults { discrete, continuous }
    record LinewidthScaleDefaultsPart { discrete, continuous }
    record ScaleDefaults { color, shape, linetype, alpha, size, linewidth }
    record ScaleDefaultsPart { color, shape, linetype, alpha, size, linewidth }

    record PlotTheme {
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
    }

    // ── Theme parts: the sparse mirrors a `ThemePart` carries ──

    enum TextElementClear {
        0 => Font,
        1 => FontFamily,
        2 => FontWeight,
        3 => FontWidth,
        4 => FontStyle,
        5 => Color,
        6 => Size,
        7 => Align,
        8 => Valign,
        9 => Angle,
        10 => Lineheight,
        11 => Tracking,
        12 => Underline,
        13 => Strikethrough,
        14 => Margin,
        15 => TextStroke,
        16 => TextLinewidth,
        17 => Markdown,
        18 => Filter,
    }

    enum LineElementClear {
        0 => Color,
        1 => Width,
        2 => Linetype,
        3 => Style,
        4 => Cap,
        5 => Join,
        6 => Filter,
    }

    enum RectElementClear {
        0 => Fill,
        1 => Color,
        2 => Width,
        3 => Linetype,
        4 => Style,
        5 => CornerRadius,
        6 => Filter,
    }

    record TextElementPart { value, clears }
    record LineElementPart { value, clears }
    record RectElementPart { value, clears }

    record AxisThemePart {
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
    record KeyThemePart { frame, width, height, spacing }
    record BarThemePart { length, width, frame }
    record LegendThemePart { background, title, margin, padding, direction, axis, key, bar }

    record PointDefaultsPart { size_pt, shape, fill, stroke, stroke_width_pt, marker_outline_pt }
    record LineDefaultsPart { stroke, linewidth_pt, cap, join }
    record ShapeDefaultsPart { fill, stroke, linewidth_pt, cap, join }
    record TextDefaultsPart {
        size_pt,
        font,
        font_clear,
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
    record GeomThemePart { point, line, polygon, text }

    record TableCellThemePart { text, background, padding }
    record TableHeadingPart { all, spanner, column_label, stub_head }
    record RegionRulesPart { horizontal, vertical, frame }
    record TableRulesPart { all, header, labels, stub, body, footer, row_group, summary, grand_summary }

    enum RichTextSheetBase {
        0 => Inherit,
        1 => Default,
        2 => Empty,
    }
    record RichTextSheetPart { base, entries }

    record PlotThemePart {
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
    }

}

// `Theme` / `ThemePart` are hand-rolled rather than `record`: their
// decode guards the trailing `scales` on the record's declared end,
// the way `AxisTheme`'s once did for `label_location` — a document
// written before scale defaults existed must still read, and the macro
// form has no way to express an absent tail.
const _: () = {
    #[allow(unused_variables, dead_code)]
    fn every_field_listed(v: &Theme) {
        let Theme {
            palette,
            scales,
            text,
            line,
            rect,
            title,
            subtitle,
            caption,
            text_align_to,
            background,
            margin,
            padding,
            plot,
            table,
            locale,
            rich_text,
        } = v;
        let _ = (scales,);
    }
};

#[cfg(feature = "document-write")]
impl Encode for Theme {
    fn encode(&self, w: &mut Writer) {
        let body = w.detached(|w| {
            self.palette.encode(w);
            self.text.encode(w);
            self.line.encode(w);
            self.rect.encode(w);
            self.title.encode(w);
            self.subtitle.encode(w);
            self.caption.encode(w);
            self.text_align_to.encode(w);
            self.background.encode(w);
            self.margin.encode(w);
            self.padding.encode(w);
            self.plot.encode(w);
            self.table.encode(w);
            self.locale.encode(w);
            self.rich_text.encode(w);
            self.scales.encode(w);
        });
        w.bytes(&body);
    }
}

#[cfg(feature = "document-read")]
impl Decode for Theme {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DocumentError> {
        let len = r.count()?;
        let end = r.pos() + len;
        let out = (|r: &mut Reader<'_>| {
            Ok(Theme {
                palette: Decode::decode(r)?,
                text: Decode::decode(r)?,
                line: Decode::decode(r)?,
                rect: Decode::decode(r)?,
                title: Decode::decode(r)?,
                subtitle: Decode::decode(r)?,
                caption: Decode::decode(r)?,
                text_align_to: Decode::decode(r)?,
                background: Decode::decode(r)?,
                margin: Decode::decode(r)?,
                padding: Decode::decode(r)?,
                plot: Decode::decode(r)?,
                table: Decode::decode(r)?,
                locale: Decode::decode(r)?,
                rich_text: Decode::decode(r)?,
                // A document written before `scales` existed ends the
                // record here; its scales fall back as they always did.
                scales: if r.pos() < end {
                    Decode::decode(r)?
                } else {
                    ScaleDefaults::default()
                },
            })
        })(r)?;
        r.skip_to(end, "Theme")?;
        Ok(out)
    }
}

const _: () = {
    #[allow(unused_variables, dead_code)]
    fn every_field_listed(v: &ThemePart) {
        let ThemePart {
            palette,
            scales,
            text,
            line,
            rect,
            title,
            subtitle,
            caption,
            text_align_to,
            background,
            margin,
            padding,
            plot,
            table,
            locale,
            rich_text,
        } = v;
        let _ = (scales,);
    }
};

#[cfg(feature = "document-write")]
impl Encode for ThemePart {
    fn encode(&self, w: &mut Writer) {
        let body = w.detached(|w| {
            self.palette.encode(w);
            self.text.encode(w);
            self.line.encode(w);
            self.rect.encode(w);
            self.title.encode(w);
            self.subtitle.encode(w);
            self.caption.encode(w);
            self.text_align_to.encode(w);
            self.background.encode(w);
            self.margin.encode(w);
            self.padding.encode(w);
            self.plot.encode(w);
            self.table.encode(w);
            self.locale.encode(w);
            self.rich_text.encode(w);
            self.scales.encode(w);
        });
        w.bytes(&body);
    }
}

#[cfg(feature = "document-read")]
impl Decode for ThemePart {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DocumentError> {
        let len = r.count()?;
        let end = r.pos() + len;
        let out = (|r: &mut Reader<'_>| {
            Ok(ThemePart {
                palette: Decode::decode(r)?,
                text: Decode::decode(r)?,
                line: Decode::decode(r)?,
                rect: Decode::decode(r)?,
                title: Decode::decode(r)?,
                subtitle: Decode::decode(r)?,
                caption: Decode::decode(r)?,
                text_align_to: Decode::decode(r)?,
                background: Decode::decode(r)?,
                margin: Decode::decode(r)?,
                padding: Decode::decode(r)?,
                plot: Decode::decode(r)?,
                table: Decode::decode(r)?,
                locale: Decode::decode(r)?,
                rich_text: Decode::decode(r)?,
                // As on `Theme`: absent means no override.
                scales: if r.pos() < end {
                    Decode::decode(r)?
                } else {
                    None
                },
            })
        })(r)?;
        r.skip_to(end, "ThemePart")?;
        Ok(out)
    }
}

#[cfg(all(test, feature = "document-read", feature = "document-write"))]
mod tests {
    use super::super::codec::test_support::{assert_roundtrip, roundtrip};
    use super::*;
    use crate::color::rgba;
    use agalma::length::{Length, MarginPart};
    use agalma::style::{HAlign, VAlign};

    /// Run a theme round-trip on a thread with a stack sized for it.
    ///
    /// Decoding a `Theme` builds the whole ~47 kB tree by value through
    /// nested record frames; in an unoptimized build that appetite sits
    /// just past the default 2 MB test-thread stack. These tests spawn a
    /// thread rather than shrink the type: a reader on a real host has
    /// the same appetite, and the alternative — forcing the decode into
    /// an iterative shape — is not complexity the format buys today.
    fn big_stack(f: impl FnOnce() + Send + 'static) {
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(f)
            .expect("spawn big-stack test thread")
            .join()
            .expect("big-stack test thread panicked");
    }

    /// `Theme` derives `PartialEq` over its whole tree, so equality after
    /// a round trip covers every one of its ~180 leaf fields at once.
    /// Running it across all six builtins exercises very different
    /// combinations of `Element::Set` / `Inherit` / `Blank`.
    #[test]
    fn every_builtin_theme_round_trips_exactly() {
        big_stack(|| {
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
        });
    }

    /// The sheet is interned, so a theme rebuilt from a document holds
    /// one `Arc` per logical sheet. That identity is what
    /// `RichShapeCache` keys on — a fresh `Arc` per label would miss the
    /// cache on every frame.
    #[test]
    fn two_themes_sharing_a_sheet_still_share_it_after_a_round_trip() {
        big_stack(|| {
            let base = Theme::default();
            let pair = vec![base.clone(), base.clone()];
            let out = roundtrip(&pair);
            assert!(std::sync::Arc::ptr_eq(&out[0].rich_text, &out[1].rich_text));
        });
    }

    #[test]
    fn a_theme_with_overrides_round_trips() {
        big_stack(|| {
            let mut theme = Theme::default();
            theme.palette.accent = rgba(0.9, 0.1, 0.2, 1.0);
            theme.title = Element::Set(TextElement {
                size_pt: Some(Length::Abs(18.0)),
                align: Some(HAlign::Center),
                valign: Some(VAlign::Top),
                angle: Some(Rotation::Degrees(0.0)),
                underline: Some(true),
                markdown: Some(true),
                margin: Some(MarginPart::all(Length::Abs(4.0))),
                ..TextElement::default()
            });
            theme.plot.panel_border = Element::Blank;
            theme.plot.legend_variants.insert(
                "compact".to_string(),
                LegendTheme {
                    ..LegendTheme::default()
                },
            );
            theme.plot.geom.point.shape = Some(std::sync::Arc::from("diamond"));
            theme.locale = crate::scales::locale::Locale::DE_DE;
            theme.plot.axis.by_channel_side[0][0].label_location = Some(TitleLocation::Inside);

            assert_eq!(roundtrip(&theme), theme);
        });
    }

    #[test]
    fn a_sparse_theme_part_round_trips() {
        big_stack(|| {
            let part = ThemePart {
                title: Some(Element::Blank),
                plot: Some(PlotThemePart {
                    legend_gap: Some(Length::Rel(2.0)),
                    ..PlotThemePart::default()
                }),
                table: Some(TableThemePart {
                    cell_padding: Some(MarginPart::all(Length::Abs(6.0))),
                    valign: Some(VAlign::Middle),
                    ..TableThemePart::default()
                }),
                ..ThemePart::default()
            };
            assert_eq!(roundtrip(&part), part);
        });
    }

    #[test]
    fn an_empty_theme_part_round_trips() {
        big_stack(|| {
            assert_eq!(roundtrip(&ThemePart::default()), ThemePart::default());
        });
    }

    #[test]
    fn a_theme_with_scale_defaults_round_trips() {
        big_stack(|| {
            use crate::plot::theme::{
                ColorScaleDefaultsPart, ScaleDefaultsPart, ShapeScaleDefaultsPart,
            };

            let mut theme = Theme::default();
            theme.scales.color.discrete = Some(vec![
                agalma::palette::ThemeColor::Accent,
                agalma::palette::ThemeColor::named("panel"),
            ]);
            theme.scales.color.continuous = Some(vec![
                agalma::palette::ThemeColor::Paper,
                agalma::palette::ThemeColor::Ink,
            ]);
            theme.scales.shape.discrete = Some(vec!["circle".into(), "square".into()]);
            theme.scales.linetype.discrete =
                Some(vec![agalma::style::solid(), agalma::style::dashed()]);
            theme.scales.alpha.continuous = Some(vec![0.2, 1.0]);
            theme.scales.size.discrete = Some(vec![Length::Abs(3.0), Length::Rel(0.5)]);
            theme.scales.linewidth.continuous = Some(vec![
                Length::Anchored(agalma::length::LengthAnchor::LineWidth, 1.0),
                Length::Anchored(agalma::length::LengthAnchor::LineWidth, 2.5),
            ]);
            assert_eq!(roundtrip(&theme), theme);

            // The sparse mirror exercises the tri-state: keep, clear, replace.
            let part = ThemePart {
                scales: Some(ScaleDefaultsPart {
                    color: Some(ColorScaleDefaultsPart {
                        discrete: Some(None),
                        continuous: Some(Some(vec![agalma::palette::ThemeColor::Ink])),
                    }),
                    shape: Some(ShapeScaleDefaultsPart {
                        discrete: Some(Some(vec!["triangle".into()])),
                        continuous: None,
                    }),
                    ..ScaleDefaultsPart::default()
                }),
                ..ThemePart::default()
            };
            assert_eq!(roundtrip(&part), part);
        });
    }

    #[test]
    fn the_cascade_wrappers_round_trip_through_every_slot() {
        big_stack(|| {
            assert_roundtrip(Element::<LineElement>::Inherit);
            assert_roundtrip(Element::<LineElement>::Blank);
            assert_roundtrip(Element::Set(LineElement {
                linewidth_pt: Some(Length::Abs(2.0)),
                ..LineElement::default()
            }));
            assert_roundtrip(PerChannel::<LineElement>::default());
            assert_roundtrip(Sided::<RectElement>::default());
            assert_roundtrip(RectElement {
                color: Some(crate::plot::theme::ThemeColor::Ink),
                border_widths_pt: Some([Some(Length::Abs(2.0)), None, None, None]),
                border_colors: Some([
                    Some(crate::plot::theme::ThemeColor::Accent),
                    None,
                    None,
                    None,
                ]),
                border_linetypes: Some([Some(std::sync::Arc::from([])), None, None, None]),
                ..RectElement::default()
            });
        });
    }

    /// The third cascade slot survives a round trip: a theme that
    /// styles the third channel must get its override back whole.
    #[test]
    fn third_channel_overrides_round_trip() {
        big_stack(|| {
            let third = Element::Set(LineElement {
                linewidth_pt: Some(Length::Abs(3.0)),
                ..LineElement::default()
            });
            let mut pc = PerChannel::<LineElement>::default();
            pc.by_channel[2] = third.clone();
            assert_roundtrip(pc);

            let mut pa = PerAxis::default();
            pa.by_channel[2].tick_length = Some(Length::Abs(42.0));
            pa.by_channel_side[2][0].tick_gap = Some(Length::Abs(9.0));
            assert_roundtrip(pa);

            let mut pp = PerAxisPart::default();
            pp.by_channel[2].tick_length = Some(Some(Length::Abs(42.0)));
            pp.by_channel_side[2][0].tick_gap = Some(Some(Length::Abs(9.0)));
            assert_roundtrip(pp);
        });
    }

    /// Documents written before the cascade widened to three channels
    /// end each record after the second slot. Hand-building that
    /// legacy layout and decoding it pins the compatibility rule: the
    /// prefix reads as before and the missing third slot decodes as
    /// the empty override.
    #[test]
    fn pre_widening_cascade_records_still_decode() {
        use super::super::codec::test_support::decode;

        let all = Element::Set(LineElement {
            linewidth_pt: Some(Length::Abs(2.0)),
            ..LineElement::default()
        });
        let c0 = Element::<LineElement>::Blank;
        let c1 = Element::Set(LineElement {
            style: Some(LineStyle::Double),
            ..LineElement::default()
        });
        let mut w = Writer::new();
        let body = w.detached(|w| {
            all.encode(w);
            c0.encode(w);
            c1.encode(w);
        });
        w.bytes(&body);
        let decoded: PerChannel<LineElement> = decode(&w.finish());
        assert_eq!(decoded.all, all);
        assert_eq!(decoded.by_channel[0], c0);
        assert_eq!(decoded.by_channel[1], c1);
        assert_eq!(decoded.by_channel[2], Element::Inherit);

        let a0 = AxisTheme {
            tick_length: Some(Length::Abs(7.0)),
            ..AxisTheme::default()
        };
        let a1 = AxisTheme {
            tick_gap: Some(Length::Abs(3.0)),
            ..AxisTheme::default()
        };
        let s0: [AxisTheme; 2] = [a0.clone(), AxisTheme::default()];
        let s1: [AxisTheme; 2] = [AxisTheme::default(), a1.clone()];
        let mut w = Writer::new();
        let body = w.detached(|w| {
            a0.encode(w);
            a0.encode(w);
            a1.encode(w);
            s0.encode(w);
            s1.encode(w);
        });
        w.bytes(&body);
        let decoded: PerAxis = decode(&w.finish());
        assert_eq!(decoded.all, a0);
        assert_eq!(decoded.by_channel[0], a0);
        assert_eq!(decoded.by_channel[1], a1);
        assert_eq!(decoded.by_channel[2], AxisTheme::default());
        assert_eq!(decoded.by_channel_side[0], s0);
        assert_eq!(decoded.by_channel_side[1], s1);
        assert_eq!(
            decoded.by_channel_side[2],
            [AxisTheme::default(), AxisTheme::default()]
        );
    }

    #[test]
    fn font_descriptors_round_trip() {
        assert_roundtrip(FontSpec {
            family: Some(vec![
                FontFamilyEntry::Named("Inter".into()),
                FontFamilyEntry::Named("Helvetica".into()),
            ]),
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
        for kind in [
            GenericFamilyKind::Serif,
            GenericFamilyKind::SansSerif,
            GenericFamilyKind::Mono,
            GenericFamilyKind::Cursive,
            GenericFamilyKind::Fantasy,
            GenericFamilyKind::SystemUi,
        ] {
            assert_roundtrip(FontFamilyEntry::Generic(kind));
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
            style: FontStyle::Italic,
            line_height: LineHeight::Absolute(14.0),
            tracking: 0.25,
            underline: true,
            strikethrough: false,
            features: vec![FontFeature {
                tag: *b"tnum",
                value: 1,
            }],
            variations: vec![FontVariation {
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
            color: Some(agalma::palette::ThemeColor::Accent),
            tracking: Some(20.0),
            underline: Some(false),
            strikethrough: Some(true),
            baseline: Some(LengthSpec::Rem(0.3)),
            text_stroke: Some(agalma::palette::ThemeColor::Ink),
            text_stroke_width: Some(LengthSpec::Pt(0.5)),
            features: Some(vec![FontFeature {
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
            background: Some(agalma::palette::ThemeColor::Paper),
            border_color: Some(agalma::palette::ThemeColor::Ink),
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
            filter: Some(agalma::filter::Filter::drop_shadow(
                agalma::length::pt(2.0),
                agalma::length::pt(3.0),
                agalma::length::pt(1.5),
                agalma::palette::ThemeColor::Ink,
            )),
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
        big_stack(|| {
            let sheet = RichTextStyleSheet::new();
            let mut w = Writer::new();
            super::encode_sheet(&sheet, &mut w);
            let bytes = w.finish();
            let mut r = Reader::new(&bytes);
            let out = super::decode_sheet(&mut r).expect("a well-formed sheet");
            assert!(r.is_empty());
            assert_eq!(out, sheet);
        });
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
