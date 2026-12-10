//! Embedding the fonts a document's text needs.
//!
//! Everywhere else, a document names a font rather than carrying it —
//! `FontSpec`, `TextStyle` and `StyleDelta` hold family names, and the
//! reader resolves them against its own font context. That is the right
//! shape when both ends share a system font set, and useless when they
//! don't: a browser's `FontContext::new()` has nothing to enumerate, so
//! every family would fall back and every glyph position would change.
//!
//! So a document *can* carry the font files for the families its text
//! mentions, and the reader registers them before anything shapes. This
//! is the one section whose contents are bytes rather than
//! configuration, and it is off by default: a system family dwarfs the
//! plot around it — 2.4 MB of Helvetica against 10 kB of plot, on macOS
//! — so the usual answer is for the consumer to register a subsetted web
//! font itself. See
//! [`WriteOptions::embed_fonts`](super::WriteOptions::embed_fonts).
//!
//! Generic families need care beyond the files. `sans-serif` is an
//! indirection through the font context, so shipping Helvetica's bytes
//! is not enough — the consumer has to be told that its `sans-serif`
//! now means Helvetica, which is what [`GenericMapping`] carries.

#[cfg(feature = "document-write")]
use std::collections::BTreeSet;

#[cfg(feature = "document-read")]
use super::codec::{Decode, Reader};
#[cfg(feature = "document-write")]
use super::codec::{Encode, Writer};
#[cfg(feature = "document-read")]
use super::DocumentError;

use super::codec::impl_codec;
#[cfg(feature = "document-write")]
use crate::plot::theme::{FontFamily, Theme};
#[cfg(feature = "document-write")]
use crate::plot::PlotComposition;
use crate::text::GenericFamilyKind;

/// One embedded font face.
#[cfg(any(feature = "document-read", feature = "document-write"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FontFace {
    /// Family name the reader should register it under.
    pub(crate) family: String,
    /// Face index within the file, for a collection (TTC / OTC).
    pub(crate) index: u32,
    /// The font file itself.
    pub(crate) bytes: Vec<u8>,
}

// Hand-written rather than through `impl_codec!`: the blanket `Vec<T>`
// impl would varint every byte, and a font file is around half bytes
// >= 128, each of which would then cost two. Raw length-prefixed bytes
// keep a file its own size.
#[cfg(feature = "document-write")]
impl Encode for FontFace {
    fn encode(&self, w: &mut Writer) {
        self.family.encode(w);
        self.index.encode(w);
        w.bytes(&self.bytes);
    }
}

#[cfg(feature = "document-read")]
impl Decode for FontFace {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DocumentError> {
        Ok(FontFace {
            family: String::decode(r)?,
            index: u32::decode(r)?,
            bytes: r.bytes()?.to_vec(),
        })
    }
}

/// Which generic families a document reinstates, and the concrete
/// families each resolved to on the writing machine.
#[cfg(any(feature = "document-read", feature = "document-write"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GenericMapping {
    /// The generic being pinned.
    pub(crate) kind: GenericFamilyKind,
    /// Concrete family names, best first.
    pub(crate) families: Vec<String>,
}

impl_codec! {
    record GenericMapping { kind, families }
}

/// The fonts a document carries: the faces themselves, plus what each
/// referenced generic family resolved to.
#[cfg(any(feature = "document-read", feature = "document-write"))]
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct EmbeddedFonts {
    /// Font files, one entry per face.
    pub(crate) faces: Vec<FontFace>,
    /// Generic-family indirections to reinstate.
    pub(crate) generics: Vec<GenericMapping>,
}

impl_codec! {
    record EmbeddedFonts { faces, generics }
}

/// What a composition's text could ask for: named families, and the
/// generics whose meaning has to travel with them.
///
/// Over-collecting is the safe direction — a family named but never
/// drawn with costs its file, while one drawn with but not collected
/// changes the output. Both lists come out sorted, so the same plot
/// embeds the same fonts in the same order.
#[cfg(feature = "document-write")]
pub(crate) fn referenced_families(comp: &PlotComposition) -> (Vec<String>, Vec<GenericFamilyKind>) {
    let mut named = BTreeSet::new();
    let mut generic: Vec<GenericFamilyKind> = Vec::new();

    collect_theme_families(&comp.theme, &mut named, &mut generic);
    collect_table_theme_families(&comp.theme.table, &mut named, &mut generic);
    for table in comp.tables.values() {
        if let Some(part) = table.theme_override_ref() {
            // The override's root text element cascades into every cell.
            if let Some(text) = &part.text {
                collect_font_spec(&text.value.font.family, &mut named, &mut generic);
            }
            if let Some(table_part) = &part.table {
                collect_table_theme_part_families(table_part, &mut named, &mut generic);
            }
        }
        // A cell's own `FontFamily` binding, which sits above the theme
        // cascade.
        for cell in table.cells_ref() {
            collect_cell_aesthetic_families(cell, &comp.scales, &mut named, &mut generic);
        }
    }
    for plot in comp.plots.values().flatten() {
        if let Some(part) = plot.theme_override_ref() {
            if let Some(text) = &part.text {
                collect_font_spec(&text.value.font.family, &mut named, &mut generic);
            }
        }
        // The `"family"` channel on the text geoms, whether constant or
        // per row. A channel names a family directly — there is no
        // generic spelling at that level.
        for (_, geom) in plot.geoms() {
            if let Some(channel) = geom.state().channels.get("family") {
                collect_channel_families(channel, &mut named);
            }
        }
    }

    // The shaper falls back through the generic a style names, and every
    // `TextStyle` carries one, so a document that embeds nothing generic
    // has no text at all on a consumer with no system fonts.
    push_generic(&mut generic, GenericFamilyKind::SansSerif);

    (named.into_iter().collect(), generic)
}

/// Add `kind` if it isn't already listed, preserving first-seen order.
#[cfg(feature = "document-write")]
fn push_generic(out: &mut Vec<GenericFamilyKind>, kind: GenericFamilyKind) {
    if !out.contains(&kind) {
        out.push(kind);
    }
}

#[cfg(feature = "document-write")]
fn collect_theme_families(
    theme: &Theme,
    named: &mut BTreeSet<String>,
    generic: &mut Vec<GenericFamilyKind>,
) {
    collect_font_spec(&theme.text.font.family, named, generic);
    // Rich-text style sheets name families per selector.
    for (_, delta) in theme.rich_text.iter() {
        if let Some(family) = &delta.family {
            named.insert(family.clone());
        }
    }
}

/// Collect the families named by one text element, when it is `Set`.
#[cfg(feature = "document-write")]
fn collect_text_element_families(
    el: &crate::plot::theme::Element<crate::plot::theme::TextElement>,
    named: &mut BTreeSet<String>,
    generic: &mut Vec<GenericFamilyKind>,
) {
    if let crate::plot::theme::Element::Set(t) = el {
        collect_font_spec(&t.font.family, named, generic);
    }
}

/// Collect the families a cell theme's text can draw with.
#[cfg(feature = "document-write")]
fn collect_cell_theme_families(
    row: &crate::plot::theme::TableCellTheme,
    named: &mut BTreeSet<String>,
    generic: &mut Vec<GenericFamilyKind>,
) {
    collect_text_element_families(&row.text, named, generic);
}

/// Collect the families a [`TableThemePart`] can draw with — the text
/// elements of every set field. Over-collecting is the safe direction:
/// a field the part leaves unset keeps the base theme's families,
/// already collected from the composition theme.
#[cfg(feature = "document-write")]
fn collect_table_theme_part_families(
    part: &crate::plot::theme::TableThemePart,
    named: &mut BTreeSet<String>,
    generic: &mut Vec<GenericFamilyKind>,
) {
    use crate::plot::theme::TableThemePart;
    // Every text-bearing field. No `..` — a field added to
    // `TableThemePart` later must fail here loudly.
    let TableThemePart {
        title,
        subtitle,
        caption,
        footnote,
        heading,
        body,
        columns,
        stub,
        row_group,
        summary,
        grand_summary,
        rules: _,
        cell_padding: _,
        title_padding: _,
        subtitle_padding: _,
        caption_padding: _,
        footnote_padding: _,
        halign: _,
        valign: _,
        spanner_gap: _,
    } = part;
    for el in [title, subtitle, caption, footnote].into_iter().flatten() {
        collect_text_element_part_families(el, named, generic);
    }
    if let Some(heading) = heading {
        for r in [
            &heading.all,
            &heading.spanner,
            &heading.column_label,
            &heading.stub_head,
        ]
        .into_iter()
        .flatten()
        {
            collect_cell_theme_part_families(r, named, generic);
        }
    }
    for rows in [body, columns].into_iter().flatten() {
        for r in [&rows.all, &rows.odd, &rows.even] {
            collect_cell_theme_part_families(r, named, generic);
        }
    }
    for r in [stub, row_group, summary, grand_summary]
        .into_iter()
        .flatten()
    {
        collect_cell_theme_part_families(r, named, generic);
    }
}

/// Collect the families named by one text-element part, when the slot
/// is `Set`.
#[cfg(feature = "document-write")]
fn collect_text_element_part_families(
    el: &crate::plot::theme::Element<crate::plot::theme::TextElementPart>,
    named: &mut BTreeSet<String>,
    generic: &mut Vec<GenericFamilyKind>,
) {
    if let crate::plot::theme::Element::Set(part) = el {
        collect_font_spec(&part.value.font.family, named, generic);
    }
}

/// Collect the families a cell-theme part's text can draw with.
#[cfg(feature = "document-write")]
fn collect_cell_theme_part_families(
    row: &crate::plot::theme::TableCellThemePart,
    named: &mut BTreeSet<String>,
    generic: &mut Vec<GenericFamilyKind>,
) {
    if let Some(text) = &row.text {
        collect_text_element_part_families(text, named, generic);
    }
}

/// Collect the families a heading cascade's four roles can draw with.
#[cfg(feature = "document-write")]
fn collect_heading_families(
    heading: &crate::plot::theme::TableHeading,
    named: &mut BTreeSet<String>,
    generic: &mut Vec<GenericFamilyKind>,
) {
    for r in [
        &heading.all,
        &heading.spanner,
        &heading.column_label,
        &heading.stub_head,
    ] {
        collect_cell_theme_families(r, named, generic);
    }
}

/// Collect the families a [`TableTheme`] can draw with — every text
/// element in its cascades. Tables draw no other text, so missing one
/// here changes the output on a consumer with no system fonts.
#[cfg(feature = "document-write")]
fn collect_table_theme_families(
    theme: &crate::plot::theme::TableTheme,
    named: &mut BTreeSet<String>,
    generic: &mut Vec<GenericFamilyKind>,
) {
    use crate::plot::theme::TableTheme;
    // Every text-bearing layer of the cascade: the four free-text
    // slots, the heading roles, both parity axes, and the layers
    // resolving over `body.all`. No `..` — a field added to
    // `TableTheme` later must fail here loudly, not hide behind it.
    let TableTheme {
        grand_summary,
        title,
        subtitle,
        caption,
        footnote,
        heading,
        body,
        columns,
        stub,
        row_group,
        summary,
        rules: _,
        cell_padding: _,
        title_padding: _,
        subtitle_padding: _,
        caption_padding: _,
        footnote_padding: _,
        halign: _,
        valign: _,
        spanner_gap: _,
    } = theme;
    for el in [title, subtitle, caption, footnote] {
        collect_text_element_families(el, named, generic);
    }
    collect_heading_families(heading, named, generic);
    for r in [
        &body.all,
        &body.odd,
        &body.even,
        &columns.all,
        &columns.odd,
        &columns.even,
        stub,
        row_group,
        summary,
        grand_summary,
    ] {
        collect_cell_theme_families(r, named, generic);
    }
}

#[cfg(feature = "document-write")]
fn collect_font_spec(
    family: &Option<FontFamily>,
    named: &mut BTreeSet<String>,
    generic: &mut Vec<GenericFamilyKind>,
) {
    match family {
        Some(FontFamily::Named(names)) => named.extend(names.iter().cloned()),
        Some(FontFamily::Chain(entries)) => {
            for entry in entries {
                match entry {
                    crate::text::FontFamilyEntry::Named(name) => {
                        named.insert(name.clone());
                    }
                    crate::text::FontFamilyEntry::Generic(kind) => push_generic(generic, *kind),
                }
            }
        }
        Some(FontFamily::Serif) => {
            push_generic(generic, GenericFamilyKind::Serif);
        }
        Some(FontFamily::SansSerif) => {
            push_generic(generic, GenericFamilyKind::SansSerif);
        }
        Some(FontFamily::Mono) => {
            push_generic(generic, GenericFamilyKind::Mono);
        }
        Some(FontFamily::Cursive) => {
            push_generic(generic, GenericFamilyKind::Cursive);
        }
        Some(FontFamily::Fantasy) => {
            push_generic(generic, GenericFamilyKind::Fantasy);
        }
        Some(FontFamily::SystemUi) => {
            push_generic(generic, GenericFamilyKind::SystemUi);
        }
        None => {}
    }
}

#[cfg(feature = "document-write")]
fn collect_channel_families(channel: &crate::plot::Channel, out: &mut BTreeSet<String>) {
    use crate::plot::Channel;
    use crate::scales::value::{DataColumn, Value};

    let mut push = |v: &Value| {
        if let Value::String(s) = v {
            out.insert(s.to_string());
        }
    };
    match channel {
        Channel::Constant(v) | Channel::RawConstant(v) => push(v),
        Channel::Data(col) | Channel::RawData(col) => {
            if let DataColumn::String(names) = col {
                for n in names {
                    out.insert(n.to_string());
                }
            }
        }
    }
}

/// Collect the family a cell's `FontFamily` binding resolves to: a raw
/// value as given, a scaled one mapped through the composition's scales
/// the way the table resolves it when drawing. A family name spelled as
/// a CSS generic pins that generic, matching how the cell reads it.
#[cfg(feature = "document-write")]
fn collect_cell_aesthetic_families(
    cell: &crate::plot::table::TableCell,
    scales: &crate::plot::ScaleRegistry,
    named: &mut BTreeSet<String>,
    generic: &mut Vec<GenericFamilyKind>,
) {
    use crate::plot::table::{CellAesthetic, TableCellAesthetic};

    for (aesthetic, binding) in &cell.aesthetics {
        if *aesthetic != TableCellAesthetic::FontFamily {
            continue;
        }
        let mapped = match binding {
            CellAesthetic::Fixed(v) => v.clone(),
            // An unregistered scale draws nothing from the binding, so
            // there is nothing to embed for it.
            CellAesthetic::Scaled(v, name) => match scales.get(name) {
                Some(scale) => scale.map(v),
                None => continue,
            },
        };
        let Some(family) = mapped.as_str() else {
            continue;
        };
        let kind = match family.to_ascii_lowercase().as_str() {
            "serif" => GenericFamilyKind::Serif,
            "sans-serif" | "sans" => GenericFamilyKind::SansSerif,
            "monospace" | "mono" => GenericFamilyKind::Mono,
            "cursive" => GenericFamilyKind::Cursive,
            "fantasy" => GenericFamilyKind::Fantasy,
            "system-ui" => GenericFamilyKind::SystemUi,
            _ => {
                named.insert(family.to_string());
                continue;
            }
        };
        push_generic(generic, kind);
    }
}

/// Resolve each family to the font files backing it.
///
/// A family the writing machine can't resolve is skipped rather than
/// refused: a document is still useful where the reader happens to have
/// that family, and the alternative is failing a write over a font the
/// plot may not even draw with.
#[cfg(feature = "document-write")]
pub(crate) fn collect(named: &[String], generics: &[GenericFamilyKind]) -> EmbeddedFonts {
    // A generic resolves to concrete families, whose files are what
    // actually has to travel.
    let mut generic_mappings = Vec::new();
    let mut wanted: BTreeSet<String> = named.iter().cloned().collect();
    for &kind in generics {
        let families = crate::text::generic_family_names(kind);
        if families.is_empty() {
            continue;
        }
        // Only the best match's files: a generic on a typical system
        // resolves to a long fallback chain, and embedding all of it
        // would dwarf the plot.
        wanted.extend(families.first().cloned());
        generic_mappings.push(GenericMapping { kind, families });
    }

    let mut faces = Vec::new();
    for family in &wanted {
        for (bytes, index) in crate::text::font_faces_for_family(family) {
            faces.push(FontFace {
                family: family.clone(),
                index,
                bytes,
            });
        }
    }
    EmbeddedFonts {
        faces,
        generics: generic_mappings,
    }
}

/// Register every embedded face, so the families a document names
/// resolve before anything shapes.
///
/// Registration is process-global and permanent, which matches how
/// [`crate::text::register_font_bytes`] works: a consumer loads a
/// document once and renders it many times.
#[cfg(feature = "document-read")]
pub(crate) fn register(fonts: &EmbeddedFonts) {
    for face in &fonts.faces {
        // The index is carried for fidelity but registration takes whole
        // files — a collection registers all its faces at once, and the
        // shaper picks among them by the attributes it was asked for.
        crate::text::register_font_bytes(face.bytes.clone());
    }
    // After the files, so the names the mapping points at exist.
    for mapping in &fonts.generics {
        crate::text::set_generic_family(mapping.kind, &mapping.families);
    }
}

#[cfg(all(test, feature = "document-write"))]
mod tests {
    use super::*;
    use crate::composition::{beside, Patch};
    use crate::plot::scale;
    use crate::plot::table::{TableCell, TableCellAesthetic, TableCellKind};
    use crate::plot::theme::{FontSpec, TextElement, TextElementPart, ThemePart};
    use crate::plot::Table;
    use crate::scales::value::Value;

    /// Every family a table can draw with is collected: the override's
    /// root text, a raw cell binding, a scaled one mapped through the
    /// composition's scales, and a generic spelled as a cell value.
    #[test]
    fn a_tables_families_are_collected() {
        let layout = || beside(Patch::new("t"), Patch::new("u"));
        let part = ThemePart {
            text: Some(TextElementPart {
                value: TextElement {
                    font: FontSpec {
                        family: Some(FontFamily::Named(vec!["Override Sans".into()])),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                clears: Vec::new(),
            }),
            ..Default::default()
        };
        let table = Table::new(&layout(), "t")
            .cells([
                TableCell::new(TableCellKind::Body { row: 0 }, 0, 0, "a")
                    .fixed(TableCellAesthetic::FontFamily, "Raw Mono"),
                TableCell::new(TableCellKind::Body { row: 0 }, 0, 1, "b").scaled(
                    TableCellAesthetic::FontFamily,
                    "k",
                    "family",
                ),
                TableCell::new(TableCellKind::Body { row: 1 }, 1, 0, "c")
                    .fixed(TableCellAesthetic::FontFamily, "Serif"),
                // An unregistered scale draws nothing, so embeds nothing.
                TableCell::new(TableCellKind::Body { row: 1 }, 1, 1, "d").scaled(
                    TableCellAesthetic::FontFamily,
                    "k",
                    "missing",
                ),
            ])
            .theme_override(part);
        let comp = PlotComposition::new(&layout())
            .add_scale(
                "family",
                scale::discrete([Value::from("k")]).range_strings(["Scaled Serif".into()]),
            )
            .with_table(table);

        let (named, generic) = referenced_families(&comp);
        for family in ["Override Sans", "Raw Mono", "Scaled Serif"] {
            assert!(
                named.iter().any(|n| n == family),
                "{family} missing from {named:?}"
            );
        }
        assert!(!named.iter().any(|n| n == "k" || n == "Serif"));
        assert!(generic.contains(&GenericFamilyKind::Serif));
    }
}
