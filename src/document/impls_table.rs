//! Codec for tables and their parts.
//!
//! `TableColumn`, `TableRow`, `TableCell`, `ColumnWidth` and the
//! role, kind and aesthetic enums are plain data with public fields, so
//! they go through [`impl_codec`]. `Table` itself is read through its
//! accessors and rebuilt through [`Table::from_cells`], so a document
//! with overlapping cells is refused by the same grid validation a
//! render would apply.

use super::codec::impl_codec;
#[cfg(feature = "document-read")]
use super::codec::{read_record, Decode, Reader};
#[cfg(feature = "document-write")]
use super::codec::{write_record, Encode, Writer};
#[cfg(feature = "document-read")]
use super::DocumentError;
use crate::plot::table::{
    CellAesthetic, ColumnWidth, Parity, TableCell, TableCellAesthetic, TableCellKind, TableColumn,
    TableColumnRole, TableRow, TableRowRole,
};
#[cfg(feature = "document-read")]
use crate::plot::theme::{AlignTo, ThemePart};
#[cfg(feature = "document-read")]
use crate::plot::Table;

impl_codec! {
    enum ColumnWidth {
        0 => Extent(extent),
        1 => Fr(weight),
    }

    record TableColumn { width, role }
    record TableRow { role, group, .. parity }

    enum TableColumnRole {
        0 => Body,
        1 => Stub,
    }

    enum Parity {
        0 => Odd,
        1 => Even,
    }
    record TableCell { text, row, col, row_span, col_span, kind, align, aesthetics }

    enum TableCellAesthetic {
        0 => Fill,
        1 => BorderColor,
        2 => BorderWidth,
        3 => BorderLinetype,
        4 => CornerRadius,
        5 => Color,
        6 => TextSize,
        7 => TextOutlineColor,
        8 => TextOutlineWidth,
        9 => FontFamily,
        10 => FontWeight,
        11 => FontWidth,
        12 => FontStyle,
        13 => LineHeight,
        14 => Tracking,
        15 => Underline,
        16 => Strikethrough,
        17 => Align,
        18 => BorderWidthTop,
        19 => BorderWidthRight,
        20 => BorderWidthBottom,
        21 => BorderWidthLeft,
        22 => Valign,
    }

    enum CellAesthetic {
        0 => Fixed(value),
        1 => Scaled(value, name),
        2 => Themed(color),
    }

    enum TableRowRole {
        0 => Body,
        1 => Header,
        2 => Footer,
    }

    enum TableCellKind {
        0 => Title,
        1 => Subtitle,
        2 => Caption,
        3 => Spanner,
        4 => ColumnLabel,
        5 => StubHead,
        6 => Stub { row },
        7 => Body { row },
        8 => RowGroup,
        9 => Summary { row },
        10 => Footnote,
        11 => GrandSummary { row },
        12 => StubRowGroup,
    }
}

#[cfg(feature = "document-write")]
impl Encode for crate::plot::Table {
    fn encode(&self, w: &mut Writer) {
        write_record(w, |w| {
            self.cells_ref().encode(w);
            self.columns().encode(w);
            self.rows().encode(w);
            self.theme_override_ref().encode(w);
            self.has_anatomy_chrome().encode(w);
            self.aligned_to().encode(w);
        });
    }
}

/// Decode a table's body and rebuild it bound to `patch`, validating
/// against the bare composition's patch ids the way
/// [`Table::try_new`](crate::plot::Table::try_new) would. The patch id
/// travels as the map key in the `TABL` chunk body, so the caller
/// threads it in.
#[cfg(feature = "document-read")]
pub(crate) fn decode_table_for(
    r: &mut Reader<'_>,
    bare: &crate::composition::Composition,
    patch: String,
) -> Result<Table, DocumentError> {
    let (cells, columns, rows, theme_override, anatomy_chrome, align_to) =
        read_record(r, "Table", |r| {
            Ok((
                Vec::<TableCell>::decode(r)?,
                Vec::<TableColumn>::decode(r)?,
                Vec::<TableRow>::decode(r)?,
                Option::<ThemePart>::decode(r)?,
                bool::decode(r)?,
                Option::<AlignTo>::decode(r)?,
            ))
        })?;
    Table::from_cells(
        bare,
        patch,
        cells,
        columns,
        rows,
        theme_override,
        anatomy_chrome,
        align_to,
    )
    .map_err(|e| DocumentError::Invalid {
        what: "table",
        why: e.to_string(),
    })
}

#[cfg(all(test, feature = "document-write", feature = "document-read"))]
mod tests {
    use super::*;

    /// A record the pre-parity writer produced — `role` and `group`
    /// with no tail — decodes with `parity: None`, exactly what the
    /// older writer meant.
    #[test]
    fn a_row_record_without_the_parity_tail_decodes() {
        let mut w = Writer::new();
        let body = w.detached(|w| {
            TableRowRole::Body.encode(w);
            None::<u32>.encode(w);
        });
        w.bytes(&body);
        let bytes = w.finish();
        let mut r = Reader::new(&bytes);
        assert_eq!(
            TableRow::decode(&mut r).expect("a pre-parity record"),
            TableRow::default(),
        );
        assert!(r.is_empty());
    }
}
