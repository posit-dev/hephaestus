//! The high-level table API: a [`Table`] occupies a named patch in a
//! [`Composition`] the same way a [`Plot`](crate::plot::Plot) does, so
//! tables and plots mix freely in one layout and travel together in a
//! plot document.
//!
//! A table is a **grid of positioned [`TableCell`]s the caller
//! arranges**: every cell carries its grid position, its spans, and a
//! [`TableCellKind`] saying what it is structurally. Hephaestus owns no
//! arrangement — stub-to-front reordering, spanner runs, row-group
//! interleaving are the producer's job (ggsql's table layout solves
//! exactly this and hands over a solved grid, the way its HTML writer
//! iterates one). Number formatting is likewise the producer's job:
//! cells hold plain strings. Styling comes entirely from
//! [`TableTheme`], driven by cell
//! *kinds* — a column label is a `ColumnLabel` cell, not "whatever is
//! in row 0" — and the draw path reads only resolved theme values.
//!
//! Cell aesthetics are set per cell as [`CellAesthetic`] values keyed
//! by [`TableCellAesthetic`] — **fixed** (an output-space value that
//! bypasses scales, like a geom's `Raw(...)` channel) or **scaled** (a
//! value plus a scale name, mapped through the composition's
//! `ScaleRegistry` exactly as a geom channel is). The value is
//! typically the cell's own, but any cell can carry any value, so one
//! cell can style an entire row's cells. Cell aesthetics sit above the
//! structural theme; both kinds travel in plot documents.
//!
//! Columns and rows additionally carry structural metadata
//! ([`TableColumn`], [`TableRow`]). Two fields are layout inputs the
//! render reads — a column's pinned [`TableColumn::width`] and a row's
//! [`TableRow::group`] tag, which drives the row-group rule. The
//! roles ([`TableColumn::role`], [`TableRow::role`]) are never read at
//! render time — styling stays kind-driven — and exist so the
//! producer's structural claims travel with the table (documents
//! included) for consumers that introspect structure, and for future
//! behavior like sticky rows in scrolling tables.
//!
//! In the patch, a table is a measured cell in [`Slot::Panel`] — plus,
//! with [`Table::anatomy_chrome`], three zero-width measures reserving
//! the patch's Title, Subtitle and Caption bands. Its own geometry is
//! solved by a private inner [`crate::layout::Grid`] with `Auto` /
//! `Fixed` / `Fr` tracks, the same technique the legend's discrete
//! stack uses. With `Auto` composition tracks the table sizes itself
//! to its content; in a panel larger than the table, the solved table
//! is anchored by [`TableTheme::halign`] / [`TableTheme::valign`]
//! (anatomy mode ignores `valign` and top-packs).
//!
//! Cell text **softwraps at its solved width**: a cell whose track
//! comes out narrower than its text — a pinned [`ColumnWidth`], the
//! common case being an `Fr` column taking whatever the content-sized
//! columns leave — re-breaks onto multiple lines and its `Auto` row
//! grows to fit. Unpinned columns size to content and never wrap, and
//! [`PlotComposition::natural_size`](crate::plot::PlotComposition::natural_size)
//! reports the width at which nothing needs to.
//!
//! [`TableTheme::halign`]: crate::plot::theme::TableTheme::halign
//! [`TableTheme::valign`]: crate::plot::theme::TableTheme::valign

use std::sync::Arc;

use crate::composition::{
    Composition, Patch, Slot, Span, PANEL_COL, PLOT_BOTTOM, PLOT_LEFT, PLOT_RIGHT, PLOT_TOP,
};
use crate::geometry::{Affine, Rect, Shape as _, Size};
use crate::layout::{Cell, CellId, Extent, Grid, Measure, Placement, Track, WidthHint};
use crate::path::FillRule;
use crate::pick::PickId;
use crate::plot::chrome::root_text_pt;
use crate::plot::chrome::text::{
    chrome_rich_run, rich_chrome_for, rich_chrome_for_against, rotated_wrap_width,
    text_outline_from, text_outline_from_against, text_style_from, RichChrome,
};
use crate::plot::pick::{item_scope, part_scope, table_scope, PlotPart};
use crate::plot::plot::PlotError;
use crate::plot::theme::{
    rect_concrete_defaults, text_concrete_defaults, Element, FontFamilyEntry, FontStyle,
    FontWeight, FontWidth, FrameSide, GenericFamilyKind, HAlign, InteriorOrientation, Length,
    RectElement, ResolvedTableCells, Rotation, RulePosition, RuleRegion, TableCellTheme,
    TableTheme, TextElement, Theme, ThemeColor, ThemePart, VAlign,
};
use crate::scales::Value;
use crate::scene::SceneBuilder;
use crate::stroke::Stroke;

/// The structural metadata of one grid column. Not styling: `role` is the producer's claim about the column's
/// place in the table's structure, carried (documents included) for
/// consumers that introspect structure and for future behavior like
/// sticky columns — the renderer's styling stays kind-driven and never
/// reads it. `width` is the one render-visible field, and it is
/// layout, not styling.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TableColumn {
    /// Column width. `None` sizes to content; `Some` pins the track.
    pub width: Option<ColumnWidth>,
    /// The column's structural role. Inert at render time.
    pub role: TableColumnRole,
}

/// A pinned column width: a definite extent, or a share of what the
/// other columns leave behind.
#[derive(Debug, Clone, PartialEq)]
pub enum ColumnWidth {
    /// A definite extent. A `percent` component resolves against the
    /// panel's width.
    Extent(Extent),
    /// A fractional share of the panel width left over after the
    /// content-sized and extent columns take theirs — CSS `fr`. The
    /// one width that fills the table to its panel: with an `Fr`
    /// column present the inner grid claims the panel's whole width.
    /// Cells whose text is wider than the solved share wrap onto
    /// multiple lines, so the weight must be positive and finite.
    ///
    /// At [`PlotComposition::natural_size`] the column floors at its
    /// content's natural width — the size at which nothing wraps.
    /// Wrapping triggers only under a definite panel width: an `Auto`
    /// composition track containing the table sizes to the table, so
    /// an `Fr` column inside one renders at that floor.
    ///
    /// [`PlotComposition::natural_size`]: crate::plot::PlotComposition::natural_size
    Fr(f64),
}

impl From<Extent> for ColumnWidth {
    fn from(width: Extent) -> Self {
        ColumnWidth::Extent(width)
    }
}

/// The structural role of a grid column — the column-level parallel
/// of [`TableRowRole`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TableColumnRole {
    /// An ordinary data column.
    #[default]
    Body,
    /// A stub column, holding row labels.
    Stub,
}

/// The structural metadata of one grid row. `role` is never read at
/// render time — styling stays kind-driven, and the header rule
/// derives from header-cell kinds — and travels with the table so a
/// consumer never has to infer row structure by inspecting cells
/// (sticky headers / footers in scrolling tables). `group` and
/// `parity` are render inputs: they drive the row-group rule and the
/// striping layer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TableRow {
    /// The row's structural role.
    pub role: TableRowRole,
    /// The row's row-group membership. Rows sharing a tag form one
    /// group, and the `row_group` rule claims the boundaries where
    /// two different groups meet — a group against ungrouped rows
    /// (the heading above, an ungrouped stretch, the table's end)
    /// carries no row-group rule. `None` opts the row out of
    /// grouping. Read at render time, unlike `role`.
    pub group: Option<u32>,
    /// The row's striping parity. `None` derives it from position —
    /// the first body row is [`Parity::Odd`], alternating from there.
    pub parity: Option<Parity>,
}

/// Which of the theme's two alternating body layers a row resolves
/// with — `body.odd` or `body.even` in the table theme. Positional
/// striping counts the first body row as [`Parity::Odd`]; a row
/// override ([`Table::row_parity`]) restates it explicitly, so a
/// consumer reordering, filtering or grouping rows can keep the
/// striping where it wants it without lying about row ordinals —
/// which carry pick identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Parity {
    /// The theme's `odd` layer — the first body row's, positionally.
    Odd,
    /// The theme's `even` layer — the second body row's, positionally.
    Even,
}

impl Parity {
    /// The parity a 0-based body row ordinal implies positionally.
    pub(crate) fn of_ordinal(row: usize) -> Self {
        if row % 2 == 0 {
            Parity::Odd
        } else {
            Parity::Even
        }
    }
}

/// The structural role of a grid row.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TableRowRole {
    /// An ordinary body row.
    #[default]
    Body,
    /// A header row (title block, spanners, column labels).
    Header,
    /// A footer row (summaries, caption, footnotes).
    Footer,
}

/// A table bound to a named patch: a grid of positioned [`TableCell`]s
/// the caller arranges. See the module docs for the model.
#[derive(Debug, Clone)]
pub struct Table {
    patch_id: Arc<str>,
    cells: Vec<TableCell>,
    /// Grid-column-indexed structural blessings. May be shorter than
    /// the derived column count; missing entries use the default.
    columns: Vec<TableColumn>,
    /// Grid-row-indexed structural blessings, same padding rule.
    rows: Vec<TableRow>,
    theme_override: Option<ThemePart>,
    anatomy_chrome: bool,
    align_to: Option<crate::plot::theme::AlignTo>,
    /// Shape markdown cells for an in-place editor — viewer state set
    /// through [`crate::plot::PlotComposition::set_label_editing`],
    /// never document state.
    label_editing: bool,
}

impl Table {
    /// Bind a table to `patch_id`.
    ///
    /// # Panics
    ///
    /// Panics when the composition has no patch with that id — see
    /// [`Self::try_new`] for the fallible form.
    pub fn new(composition: &Composition, patch_id: impl Into<String>) -> Self {
        match Self::try_new(composition, patch_id) {
            Ok(table) => table,
            Err(e) => panic!("{e}"),
        }
    }

    /// [`Self::new`] but reports an unknown patch id instead of
    /// panicking — for ids that come from configuration or user input
    /// rather than a literal in the calling code.
    pub fn try_new(
        composition: &Composition,
        patch_id: impl Into<String>,
    ) -> Result<Self, PlotError> {
        let patch_id: String = patch_id.into();
        if !composition.contains_patch_id(&patch_id) {
            return Err(PlotError::UnknownPatch(patch_id));
        }
        Ok(Self {
            patch_id: Arc::from(patch_id),
            cells: Vec::new(),
            columns: Vec::new(),
            rows: Vec::new(),
            theme_override: None,
            anatomy_chrome: false,
            align_to: None,
            label_editing: false,
        })
    }

    /// Shape the table's markdown cells for in-place editing, so a
    /// trailing blank line in a cell keeps the empty paragraph the
    /// caret lands on. Off by default; the composition sets it for
    /// the length of an editing session.
    pub(crate) fn set_label_editing(&mut self, on: bool) {
        self.label_editing = on;
    }

    /// Build a table from already-decoded parts, running the same
    /// grid validation as [`Table::validate`]. This is the document
    /// reader's reconstruction path; callers assembling a table by
    /// hand want the builder methods.
    #[cfg(feature = "document-read")]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_cells(
        composition: &Composition,
        patch_id: String,
        cells: Vec<TableCell>,
        columns: Vec<TableColumn>,
        rows: Vec<TableRow>,
        theme_override: Option<ThemePart>,
        anatomy_chrome: bool,
        align_to: Option<crate::plot::theme::AlignTo>,
    ) -> Result<Self, PlotError> {
        let mut table = Self::try_new(composition, patch_id)?;
        table.cells = cells;
        table.columns = columns;
        table.rows = rows;
        table.theme_override = theme_override;
        table.anatomy_chrome = anatomy_chrome;
        table.align_to = align_to;
        table.validate()?;
        Ok(table)
    }

    /// The patch this table is bound to.
    pub fn patch_id(&self) -> &str {
        &self.patch_id
    }

    /// Add a positioned cell. The caller arranges the grid; the table
    /// validates spans and overlaps at wire time.
    pub fn cell(mut self, cell: TableCell) -> Self {
        self.cells.push(cell);
        self
    }

    /// Add several positioned cells at once.
    pub fn cells(mut self, cells: impl IntoIterator<Item = TableCell>) -> Self {
        self.cells.extend(cells);
        self
    }

    /// Set grid column `col`'s whole metadata record, replacing any
    /// width or role set on it before. Every column setter addresses
    /// its column by grid index, so they compose in any order;
    /// columns never described keep the default (content-sized, body
    /// role).
    pub fn column(mut self, col: usize, column: TableColumn) -> Self {
        *self.column_mut(col) = column;
        self
    }

    /// Pin grid column `col`'s width. Accepts an [`Extent`] directly,
    /// or a [`ColumnWidth`] for an `fr` share; unpinned columns size
    /// to content.
    pub fn column_width(mut self, col: usize, width: impl Into<ColumnWidth>) -> Self {
        self.column_mut(col).width = Some(width.into());
        self
    }

    /// Give grid column `col` an `fr` share of the width the other
    /// columns leave behind. Builder form of [`Table::column_width`]
    /// with [`ColumnWidth::Fr`].
    pub fn column_fr(self, col: usize, fr: f64) -> Self {
        self.column_width(col, ColumnWidth::Fr(fr))
    }

    /// Bless grid column `col` with a structural role — inert metadata
    /// carried for consumers, never a styling input.
    pub fn column_role(mut self, col: usize, role: TableColumnRole) -> Self {
        self.column_mut(col).role = role;
        self
    }

    /// Bless grid column `col` as a stub. Builder form of
    /// [`Table::column_role`] with [`TableColumnRole::Stub`].
    pub fn stub_column(self, col: usize) -> Self {
        self.column_role(col, TableColumnRole::Stub)
    }

    /// Bless grid row `row` with a structural role — inert metadata
    /// carried for consumers, never a styling input.
    pub fn row_role(mut self, row: usize, role: TableRowRole) -> Self {
        self.row_mut(row).role = role;
        self
    }

    /// Bless grid row `row` as a header row. Builder form of
    /// [`Table::row_role`] with [`TableRowRole::Header`].
    pub fn header_row(self, row: usize) -> Self {
        self.row_role(row, TableRowRole::Header)
    }

    /// Bless grid row `row` as a footer row. Builder form of
    /// [`Table::row_role`] with [`TableRowRole::Footer`].
    pub fn footer_row(self, row: usize) -> Self {
        self.row_role(row, TableRowRole::Footer)
    }

    /// Tag grid row `row` as belonging to row group `group`. Rows
    /// sharing a tag form one group; the `row_group` rule claims the
    /// boundaries where two different groups meet. A consumer tagging
    /// rows should also place the group's label — a full-width
    /// [`TableCellKind::RowGroup`] cell or a stub-placed
    /// [`TableCellKind::StubRowGroup`] one — itself; the tag only
    /// drives the rule. Tag the label row as
    /// well — an untagged label row splits the group in two, so no
    /// boundary registers above it. Which tag the label row carries
    /// chooses the band's framing: the group's own tag draws the
    /// separator above the band only; a tag of its own draws one on
    /// both edges, boxing the band.
    pub fn row_group(mut self, row: usize, group: u32) -> Self {
        self.row_mut(row).group = Some(group);
        self
    }

    /// Pin grid row `row`'s striping parity, overriding the one its
    /// body cells' ordinals imply. The override styles the row's body
    /// and stub cells through the named alternating layer and leaves
    /// the ordinals — and with them pick identity — untouched.
    pub fn row_parity(mut self, row: usize, parity: Parity) -> Self {
        self.row_mut(row).parity = Some(parity);
        self
    }

    /// Install a sparse theme override merged over the composition's
    /// theme for this table only.
    pub fn theme_override(mut self, part: ThemePart) -> Self {
        self.theme_override = Some(part);
        self
    }

    /// Reserve the patch's Title / Subtitle / Caption anatomy tracks
    /// for the table's own chrome. The table still draws its title,
    /// subtitle and caption itself — styled by the table theme, boxed
    /// by the table's rule regions — but the bands they occupy are the
    /// shared anatomical ones, so they align with (and reserve room
    /// for, in both directions) the titles, subtitles and captions of
    /// neighboring plots and tables.
    ///
    /// In this mode the table top-packs: heading in the Title and
    /// Subtitle bands, body rows immediately below the Subtitle band,
    /// caption in the Caption band, and any leftover height pools
    /// between the body and the caption. [`TableTheme::valign`] is
    /// ignored; `halign` still anchors horizontally against the panel
    /// width. `Footnote` cells stay with the body — they have no plot
    /// counterpart to align with.
    ///
    /// The arrangement constraint: title and subtitle cells must
    /// occupy the leading rows and caption cells the trailing rows,
    /// with no row span crossing either boundary (a [`PlotError`]
    /// otherwise). Tables without some or all of those cell kinds are
    /// fine — they reserve empty bands that still pick up a neighbor's
    /// size.
    ///
    /// [`TableTheme::valign`]: crate::plot::theme::TableTheme::valign
    pub fn anatomy_chrome(mut self, anatomy_chrome: bool) -> Self {
        self.anatomy_chrome = anatomy_chrome;
        self
    }

    /// Which region the table aligns to horizontally — the panel
    /// column only, or the full plot interior (everything inside
    /// margin and padding, chrome columns included). This is the
    /// whole-table counterpart of a plot's `text_align_to`: it sets
    /// the column span of the body region and, with
    /// [`Table::anatomy_chrome`], of the band reservations, so it is
    /// what [`TableTheme::halign`] anchors against. Unset, the table
    /// follows the theme's `text_align_to`, so a figure-wide setting
    /// carries the table along. Only observable where the table's block
    /// column has chrome outside the panel column — a patch stacked
    /// over a plot with a wide axis, say.
    ///
    /// [`TableTheme::halign`]: crate::plot::theme::TableTheme::halign
    pub fn align_to(mut self, align_to: crate::plot::theme::AlignTo) -> Self {
        self.align_to = Some(align_to);
        self
    }

    // ── Accessors (the document codec reads through these) ───────────

    /// The positioned cells, in insertion order.
    pub fn cells_ref(&self) -> &[TableCell] {
        &self.cells
    }

    /// The text of the first cell filling `slot`, when one exists.
    pub fn slot_text(&self, slot: TableTextSlot) -> Option<&str> {
        self.cells
            .iter()
            .find(|cell| slot.matches(&cell.kind))
            .map(|cell| cell.text.as_str())
    }

    /// Set the text of the first cell filling `slot`. True when such a
    /// cell exists. A slot is one cell by convention; where a kind
    /// legitimately repeats (several footnote rows), the first fills
    /// the slot and the rest are untouched.
    pub fn set_slot_text(&mut self, slot: TableTextSlot, text: &str) -> bool {
        match self.cells.iter_mut().find(|cell| slot.matches(&cell.kind)) {
            Some(cell) => {
                cell.text = text.to_string();
                true
            }
            None => false,
        }
    }

    /// The column-label cells, as `(grid column, text)` pairs in column
    /// order.
    pub fn column_labels(&self) -> Vec<(u16, &str)> {
        let mut labels: Vec<(u16, &str)> = self
            .cells
            .iter()
            .filter(|cell| matches!(cell.kind, TableCellKind::ColumnLabel))
            .map(|cell| (cell.col, cell.text.as_str()))
            .collect();
        labels.sort_by_key(|(col, _)| *col);
        labels
    }

    /// Set the text of the topmost column-label cell at grid column
    /// `col`. True when such a cell exists.
    pub fn set_column_label(&mut self, col: u16, text: &str) -> bool {
        self.set_kind_at_col(TableCellKind::ColumnLabel, col, text)
    }

    /// The spanner cells, as `(grid column, text)` pairs in column
    /// order, keyed by the column each spanner starts at.
    pub fn spanner_labels(&self) -> Vec<(u16, &str)> {
        let mut labels: Vec<(u16, &str)> = self
            .cells
            .iter()
            .filter(|cell| matches!(cell.kind, TableCellKind::Spanner))
            .map(|cell| (cell.col, cell.text.as_str()))
            .collect();
        labels.sort_by_key(|(col, _)| *col);
        labels
    }

    /// Set the text of the spanner cell starting at grid column `col`.
    /// True when such a cell exists.
    pub fn set_spanner(&mut self, col: u16, text: &str) -> bool {
        self.set_kind_at_col(TableCellKind::Spanner, col, text)
    }

    /// Set the text of the topmost cell of `kind` starting at grid
    /// column `col`. True when such a cell exists.
    fn set_kind_at_col(&mut self, kind: TableCellKind, col: u16, text: &str) -> bool {
        let mut target: Option<usize> = None;
        for (index, cell) in self.cells.iter().enumerate() {
            if cell.kind == kind && cell.col == col {
                let better = target.is_none_or(|t| cell.row < self.cells[t].row);
                if better {
                    target = Some(index);
                }
            }
        }
        match target {
            Some(index) => {
                self.cells[index].text = text.to_string();
                true
            }
            None => false,
        }
    }

    /// The grid-column structural blessings (may be shorter than the
    /// derived column count).
    pub fn columns(&self) -> &[TableColumn] {
        &self.columns
    }

    /// The grid-row structural blessings (may be shorter than the
    /// derived row count).
    pub fn rows(&self) -> &[TableRow] {
        &self.rows
    }

    /// Install or clear the table's sparse theme override.
    pub fn set_theme_override(&mut self, part: Option<ThemePart>) {
        self.theme_override = part;
    }

    /// The table's sparse theme override, if set.
    pub fn theme_override_ref(&self) -> Option<&ThemePart> {
        self.theme_override.as_ref()
    }

    /// Whether the table reserves anatomy tracks for its chrome — see
    /// [`Table::anatomy_chrome`].
    pub fn has_anatomy_chrome(&self) -> bool {
        self.anatomy_chrome
    }

    /// The per-table alignment override, if set — see
    /// [`Table::align_to`].
    pub fn aligned_to(&self) -> Option<crate::plot::theme::AlignTo> {
        self.align_to
    }

    /// Grid column `col`'s metadata, padding the vec with defaults up
    /// to it.
    fn column_mut(&mut self, col: usize) -> &mut TableColumn {
        if self.columns.len() <= col {
            self.columns.resize_with(col + 1, TableColumn::default);
        }
        &mut self.columns[col]
    }

    /// Grid row `row`'s metadata, padding the vec with defaults up to
    /// it.
    fn row_mut(&mut self, row: usize) -> &mut TableRow {
        if self.rows.len() <= row {
            self.rows.resize_with(row + 1, TableRow::default);
        }
        &mut self.rows[row]
    }

    /// The grid dimensions the cells imply: `(rows, columns)`.
    fn grid_shape(&self) -> (u16, u16) {
        // Widened before adding: a hostile document can name a span
        // running past u16::MAX, which must not panic the reader.
        let nrow = self
            .cells
            .iter()
            .map(|c| c.row as u32 + c.row_span as u32)
            .max()
            .unwrap_or(0);
        let ncol = self
            .cells
            .iter()
            .map(|c| c.col as u32 + c.col_span as u32)
            .max()
            .unwrap_or(0);
        (
            nrow.min(u16::MAX as u32) as u16,
            ncol.min(u16::MAX as u32) as u16,
        )
    }

    /// Check the grid: spans at least 1, no two cells overlapping, and
    /// the blessing vecs no longer than the grid they describe.
    /// `wire_panel` panics on a violation (a malformed grid is a
    /// programming error); the document reader returns it.
    pub(crate) fn validate(&self) -> Result<(), PlotError> {
        let patch = self.patch_id.to_string();
        if let Some(c) = self
            .cells
            .iter()
            .find(|c| c.row_span == 0 || c.col_span == 0)
        {
            return Err(PlotError::TableCellSpan {
                patch,
                row: c.row,
                col: c.col,
            });
        }
        let (nrow, ncol) = self.grid_shape();
        if self.columns.len() > ncol as usize || self.rows.len() > nrow as usize {
            return Err(PlotError::TableSpecOutOfRange { patch });
        }
        if let Some((col, _)) = self
            .columns
            .iter()
            .enumerate()
            .find(|(_, c)| match c.width {
                // Rejects NaN and infinity along with zero and
                // negatives.
                Some(ColumnWidth::Fr(f)) => !(f.is_finite() && f > 0.0),
                _ => false,
            })
        {
            return Err(PlotError::TableColumnWeight { patch, col });
        }
        // A span running past u16::MAX is refused rather than
        // saturated: `grid_shape` clamps only because the inner grid's
        // track vectors can't be longer anyway.
        if self.cells.iter().any(|c| {
            c.row as u32 + c.row_span as u32 > u16::MAX as u32
                || c.col as u32 + c.col_span as u32 > u16::MAX as u32
        }) {
            return Err(PlotError::TableSpecOutOfRange { patch });
        }
        // Cells sharing a grid row must agree on the row ordinal: it
        // drives striping parity and pick identity, so a disagreement
        // would corrupt both silently. Keyed on the cell's top edge —
        // a rowspanned cell names only the row it starts in.
        let mut ordinals = std::collections::HashMap::new();
        for c in &self.cells {
            if let Some(ordinal) = c.kind.item() {
                if ordinals
                    .insert(c.row, ordinal)
                    .is_some_and(|o| o != ordinal)
                {
                    return Err(PlotError::TableRowOrdinal { patch, row: c.row });
                }
            }
        }
        // Pairwise rectangle intersection rather than a bitmap: grid
        // coordinates are u16, so a bitmap costs up to 4 GiB on a
        // sparse grid far from the origin, and walking every covered
        // position lets one giant span force billions of iterations.
        // Widened to u32 — `row + row_span` can exceed u16.
        let extent = |c: &TableCell| {
            (
                c.row as u32,
                c.col as u32,
                c.row as u32 + c.row_span as u32,
                c.col as u32 + c.col_span as u32,
            )
        };
        // The pairwise walk is quadratic, so a grid whose cells cover
        // a modest total area first proves itself overlap-free by
        // marking covered positions — linear in that area. The walk
        // still runs whenever the marks collide or the area is too
        // large to mark, and is what names the colliding pair.
        let area: u64 = self
            .cells
            .iter()
            .map(|c| c.row_span as u64 * c.col_span as u64)
            .sum();
        let budget = 4 * self.cells.len() as u64 + (1 << 20);
        let disjoint = area <= budget && {
            let mut covered = std::collections::HashSet::with_capacity(area as usize);
            self.cells.iter().all(|c| {
                let (r0, c0, r1, c1) = extent(c);
                (r0..r1).all(|r| (c0..c1).all(|col| covered.insert((r, col))))
            })
        };
        if !disjoint {
            for (i, a) in self.cells.iter().enumerate() {
                let (ar0, ac0, ar1, ac1) = extent(a);
                for b in &self.cells[..i] {
                    let (br0, bc0, br1, bc1) = extent(b);
                    if ar0 < br1 && br0 < ar1 && ac0 < bc1 && bc0 < ac1 {
                        return Err(PlotError::TableCellOverlap {
                            patch,
                            row: a.row.max(b.row),
                            col: a.col.max(b.col),
                        });
                    }
                }
            }
        }
        if self.anatomy_chrome {
            // Heading cells lead, caption cells trail, and nothing
            // spans across either boundary — the draw anchors each
            // block to its own band, so a cell straddling a boundary
            // would have no well-defined anchor.
            let is_heading =
                |c: &TableCell| matches!(c.kind, TableCellKind::Title | TableCellKind::Subtitle);
            let is_caption = |c: &TableCell| matches!(c.kind, TableCellKind::Caption);
            let heading_end = self
                .cells
                .iter()
                .filter(|c| is_heading(c))
                .map(|c| c.row as u32 + c.row_span as u32)
                .max()
                .unwrap_or(0);
            let caption_start = self
                .cells
                .iter()
                .filter(|c| is_caption(c))
                .map(|c| c.row as u32)
                .min()
                .unwrap_or(u32::MAX);
            for c in &self.cells {
                let (r0, _, r1, _) = extent(c);
                let misplaced_heading = is_heading(c) && r1 > heading_end.min(caption_start);
                let misplaced_caption = is_caption(c) && r0 < caption_start.max(heading_end);
                let straddling_body =
                    !is_heading(c) && !is_caption(c) && (r0 < heading_end || r1 > caption_start);
                if misplaced_heading || misplaced_caption || straddling_body {
                    return Err(PlotError::TableChromePlacement { patch, row: c.row });
                }
            }
        }
        Ok(())
    }

    // ── Layout and drawing ───────────────────────────────────────────

    /// Attach the table's measured panel cell to `patch`. The shared
    /// `theme.margin` band is already on the patch from
    /// `apply_plot_chrome`, as it is for a plot.
    pub(crate) fn wire_panel(
        &self,
        patch: Patch,
        theme: &Theme,
        registry: &crate::plot::scale::ScaleRegistry,
        dpi: f64,
        images: &Arc<crate::image_registry::ImageRegistry>,
    ) -> Patch {
        if let Err(e) = self.validate() {
            panic!("{e}");
        }
        // The horizontal region the table claims: the panel column,
        // or the full plot interior when the table (or the theme)
        // aligns to plot.
        let align_to = self.align_to.unwrap_or(theme.text_align_to);
        let (body_col, body_col_span) = match align_to {
            crate::plot::theme::AlignTo::Panel => (PANEL_COL, 1),
            crate::plot::theme::AlignTo::Edge => (PLOT_LEFT, PLOT_RIGHT - PLOT_LEFT + 1),
        };
        if !self.anatomy_chrome {
            let measure = TableMeasure {
                inner: std::rc::Rc::new(self.build_grid(theme, registry, dpi, images)),
                anatomy: false,
            };
            let (row, _, _, _) = Slot::Panel.placement();
            return patch.place_at(
                Slot::Panel.name(),
                row,
                body_col,
                Span::rc(1, body_col_span),
                Cell::measured(measure),
            );
        }
        // Anatomy-chrome mode: the heading and caption reserve the
        // patch's Title / Subtitle / Caption tracks (zero-width
        // measures, so the bands align with neighbors but nothing
        // stretches), and the body spans the rows between them. The
        // span crosses the panel's `Fr` track, so the body's measure
        // feeds nothing at render time — the panel takes the
        // leftover — while `natural_size` counts the span's deficit
        // toward the `Fr` floor.
        // One shaped grid serves all four measures.
        let inner = std::rc::Rc::new(self.build_grid(theme, registry, dpi, images));
        let mut patch = patch;
        for (slot, band) in [
            (Slot::Title, ChromeBand::Title),
            (Slot::Subtitle, ChromeBand::Subtitle),
            (Slot::Caption, ChromeBand::Caption),
        ] {
            let (row, col, _, col_span) = crate::plot::plot::title_band_placement(slot, align_to);
            patch = patch.place_at(
                slot.name(),
                row,
                col,
                Span::rc(1, col_span),
                Cell::measured(ChromeMeasure {
                    inner: std::rc::Rc::clone(&inner),
                    band,
                }),
            );
        }
        patch.place_at(
            Slot::Panel.name(),
            PLOT_TOP,
            body_col,
            Span::rc(PLOT_BOTTOM - PLOT_TOP + 1, body_col_span),
            Cell::measured(TableMeasure {
                inner,
                anatomy: true,
            }),
        )
    }

    /// Draw the table into its patch's panel rect. Reads only resolved
    /// theme values; `theme` is the already-merged effective theme.
    pub fn draw_into(
        &self,
        scene: &mut dyn SceneBuilder,
        layout: &crate::composition::CompositionLayout,
        theme: &Theme,
        registry: &crate::plot::scale::ScaleRegistry,
        dpi: f64,
        images: &Arc<crate::image_registry::ImageRegistry>,
    ) {
        let Some(panel) = layout.get(&self.patch_id, Slot::Panel) else {
            return;
        };
        if panel.x1 <= panel.x0 || panel.y1 <= panel.y0 {
            return;
        }
        scene.push_pick_scope(&table_scope(&self.patch_id));

        // The patch background, exactly as a plot would paint it —
        // phase 1 of the render loop only walks plots, so a table
        // paints its own.
        crate::plot::plot::paint_patch_background(&self.patch_id, scene, layout, theme, dpi);

        scene.push_pick_scope(&crate::plot::pick::region_scope(Slot::Panel));

        let inner = self.build_grid(theme, registry, dpi, images);
        let solved = inner.solve_at(panel.width(), dpi);

        // Anchor the solved table inside the panel: the theme's whole-
        // table `halign` / `valign` place the content bounding box
        // against the panel. With `Auto` composition tracks the panel
        // is the table's size and every anchor lands on the top-left.
        let Some(bbox) = solved.bounding_box() else {
            scene.pop_pick_scope();
            scene.pop_pick_scope();
            return;
        };
        let table_theme = &theme.table;
        let dx = match table_theme.halign {
            HAlign::Start | HAlign::Justify => 0.0,
            HAlign::Center => (panel.width() - bbox.width()) / 2.0,
            HAlign::End => panel.width() - bbox.width(),
        };
        let anchors = if self.anatomy_chrome {
            let body_top =
                Self::block_top(&solved, |k| !is_anatomy_chrome_kind(k)).unwrap_or(bbox.y0);
            let title_top = Self::block_top(&solved, |k| matches!(k, TableCellKind::Title));
            let subtitle_top = Self::block_top(&solved, |k| matches!(k, TableCellKind::Subtitle));
            let caption_top = Self::block_top(&solved, |k| matches!(k, TableCellKind::Caption));
            let band = |slot: Slot| layout.get(&self.patch_id, slot);
            let title_band = band(Slot::Title);
            let subtitle_band = band(Slot::Subtitle);
            let caption_band = band(Slot::Caption);
            // The body hangs off the Subtitle band's bottom edge:
            // whatever height neighbors put into the rows between the
            // band and the panel reappears as slack below the body.
            // A missing band rect falls back to the panel top so the
            // stack still draws contiguously.
            let body_y = subtitle_band.map_or(panel.y0, |r| r.y1);
            let band_top = |band: Option<Rect>, cell_top: Option<f64>| {
                band.map_or(body_y, |r| r.y0) - cell_top.unwrap_or(body_top)
            };
            BlockAnchors {
                offsets: [
                    crate::geometry::Vec2::new(
                        panel.x0 - bbox.x0 + dx,
                        band_top(title_band, title_top),
                    ),
                    crate::geometry::Vec2::new(
                        panel.x0 - bbox.x0 + dx,
                        band_top(subtitle_band, subtitle_top),
                    ),
                    crate::geometry::Vec2::new(panel.x0 - bbox.x0 + dx, body_y - body_top),
                    crate::geometry::Vec2::new(
                        panel.x0 - bbox.x0 + dx,
                        band_top(caption_band, caption_top),
                    ),
                ],
                title_bottom: Self::block_bottom(&solved, |k| matches!(k, TableCellKind::Title))
                    .unwrap_or(f64::NEG_INFINITY),
                subtitle_bottom: Self::block_bottom(&solved, |k| {
                    matches!(k, TableCellKind::Subtitle)
                })
                .unwrap_or(f64::NEG_INFINITY),
                caption_top: caption_top.unwrap_or(f64::INFINITY),
            }
        } else {
            let dy = match table_theme.valign {
                VAlign::Top | VAlign::Baseline => 0.0,
                VAlign::Middle => (panel.height() - bbox.height()) / 2.0,
                VAlign::Bottom => panel.height() - bbox.height(),
            };
            let offset =
                crate::geometry::Vec2::new(panel.x0 - bbox.x0 + dx, panel.y0 - bbox.y0 + dy);
            BlockAnchors::uniform(offset)
        };
        let offset_of = |kind: TableCellKind| anchors.offsets[block_index(kind)];
        let translate = |r: Rect, kind: TableCellKind| r + offset_of(kind);
        let region_slot = |kind: TableCellKind| match kind {
            TableCellKind::Title => Slot::Title,
            TableCellKind::Subtitle => Slot::Subtitle,
            TableCellKind::Caption => Slot::Caption,
            _ => Slot::Panel,
        };
        let pt_to_px = dpi / 72.0;
        let half_gap = table_theme.spanner_gap.resolve(
            root_text_pt(theme),
            crate::plot::theme::LengthAnchors::from_theme(theme),
        ) * pt_to_px
            / 2.0;

        // Backgrounds first, under every rule and label. Each fill
        // overhangs its right and bottom edges by half a device pixel
        // (clamped to the table's bounds): two abutting fills at a
        // fractional edge would otherwise antialias into a faint
        // seam of the color behind them.
        let overhang = 0.5;
        let defaults = rect_concrete_defaults();
        let mut block_bounds: [Option<Rect>; 4] = [None, None, None, None];
        for cell in &solved.cells {
            let i = block_index(cell.kind);
            block_bounds[i] = Some(match block_bounds[i] {
                Some(b) => b.union(cell.rect),
                None => cell.rect,
            });
        }
        for cell in &solved.cells {
            let Some(bg) = &cell.background else {
                continue;
            };
            let claim = translate(claim_rect(cell, half_gap), cell.kind);
            let bounds = translate(
                block_bounds[block_index(cell.kind)].unwrap_or(bbox),
                cell.kind,
            );
            // A spanner's geometry is deliberate spacing; the
            // overhang is for fills that share their whole edge
            // with a neighbor.
            let rect = if matches!(cell.kind, TableCellKind::Spanner) {
                claim
            } else {
                Rect::new(
                    claim.x0,
                    claim.y0,
                    (claim.x1 + overhang).min(bounds.x1),
                    (claim.y1 + overhang).min(bounds.y1),
                )
            };
            let bg = bg.cascade(&defaults);
            let Some(fill) = &bg.fill else {
                continue;
            };
            let radius_pt = bg
                .corner_radius
                .map(|l| l.resolve(0.0, crate::plot::theme::LengthAnchors::from_theme(theme)))
                .unwrap_or(0.0);
            let radius_px = (radius_pt * dpi / 72.0).max(0.0);
            let path: crate::path::Path = if radius_px > 0.0 {
                crate::primitives::rounded_rect(rect, radius_px)
            } else {
                rect.to_path(0.0)
            };
            if self.anatomy_chrome {
                scene.push_pick_scope(&crate::plot::pick::region_scope(region_slot(cell.kind)));
            }
            scene.push_pick_scope(&part_scope(cell.kind.part()));
            crate::plot::chrome::fill_with_filter(
                scene,
                bg.filter.as_ref(),
                FillRule::NonZero,
                &crate::brush::Brush::Solid(fill.resolve(&theme.palette)),
                &path,
                rect,
                &theme.palette,
                crate::plot::theme::LengthAnchors::from_theme(theme),
                dpi,
            );
            scene.pop_pick_scope();
            if self.anatomy_chrome {
                scene.pop_pick_scope();
            }
        }

        // Rules between regions.
        self.draw_rules(scene, &solved, &anchors, table_theme, theme, dpi);

        // Cell text on top.
        for cell in &solved.cells {
            let Some(text) = &cell.text else {
                continue;
            };
            let rect = translate(cell.rect, cell.kind);
            let rotated = cell.angle.abs() > 1e-9;
            let (_, pr, _, pl) = cell.padding_px;
            // A rotated cell draws its natural-width run rotated about
            // the centre of its rotated bounding box and never wraps:
            // the wrap box is a screen-space width and does not
            // survive the rotation. Alignment anchors the rotated
            // bounding box in screen space, so an aligned block stays
            // inside the rect — and inside the row height — the
            // measure reserved for it.
            let rotated_placement = rotated.then(|| {
                let (pt, _, pb, _) = cell.padding_px;
                let content = Rect::new(
                    rect.x0 + pl,
                    rect.y0 + pt,
                    (rect.x1 - pr).max(rect.x0 + pl),
                    (rect.y1 - pb).max(rect.y0 + pt),
                );
                let block_w = text.natural_width();
                let block_h = text.natural_height();
                let bbox_w = rotated_wrap_width(block_w, block_h, cell.angle);
                let bbox_h = rotated_wrap_width(block_h, block_w, cell.angle);
                let hf = match cell.align {
                    HAlign::Start | HAlign::Justify => 0.0,
                    HAlign::Center => 0.5,
                    HAlign::End => 1.0,
                };
                let vf = match cell.valign {
                    VAlign::Top | VAlign::Baseline => 0.0,
                    VAlign::Middle => 0.5,
                    VAlign::Bottom => 1.0,
                };
                let centre = crate::geometry::Vec2::new(
                    content.x0 + (content.width() - bbox_w).max(0.0) * hf + bbox_w * 0.5,
                    content.y0 + (content.height() - bbox_h).max(0.0) * vf + bbox_h * 0.5,
                );
                Affine::translate(centre)
                    * Affine::rotate(cell.angle)
                    * Affine::translate(crate::geometry::Vec2::new(-block_w * 0.5, -block_h * 0.5))
            });
            let content_w = (rect.width() - pl - pr).max(text.min_width());
            // A cell whose solved width is narrower than its text
            // wraps onto multiple lines: the run re-breaks at the
            // content width and per-line alignment comes from the wrap
            // box, so `Justify` justifies. A wider cell anchors its
            // natural single line by `align`.
            let wrapped = (!rotated && text.wraps_at(content_w))
                .then(|| text.wrapped_run(content_w, cell.align));
            let descender = match &wrapped {
                Some(run) => run.last_line_descender(),
                None => text.natural_last_line_descender(),
            };
            let (pt, pb) = adjusted_v_padding(cell.padding_px, descender);
            let content = Rect::new(
                rect.x0 + pl,
                rect.y0 + pt,
                (rect.x1 - pr).max(rect.x0 + pl),
                (rect.y1 - pb).max(rect.y0 + pt),
            );
            let line_h = match &wrapped {
                Some(run) => run.line_box_height(),
                None => text.natural_height(),
            };
            let x = match (&wrapped, cell.align) {
                (Some(_), _) => content.x0,
                (None, HAlign::Start | HAlign::Justify) => content.x0,
                (None, HAlign::Center) => {
                    content.x0 + (content.width() - text.natural_width()) / 2.0
                }
                (None, HAlign::End) => (content.x1 - text.natural_width()).max(content.x0),
            };
            // Baseline reads as top here, the same fallback the
            // rect-anchored chrome text path uses.
            let y = match cell.valign {
                VAlign::Top | VAlign::Baseline => content.y0,
                VAlign::Middle => content.y0 + (content.height() - line_h).max(0.0) / 2.0,
                VAlign::Bottom => (content.y1 - line_h).max(content.y0),
            };
            // A rotated cell draws from the origin of its rotated
            // frame; a flat one from its anchored point.
            let (x, y, transform) = match rotated_placement {
                Some(transform) => (0.0, 0.0, transform),
                None => (x, y, Affine::IDENTITY),
            };
            if self.anatomy_chrome {
                scene.push_pick_scope(&crate::plot::pick::region_scope(region_slot(cell.kind)));
            }
            scene.push_pick_scope(&part_scope(cell.kind.part()));
            // A column label's or spanner's item is its grid column, so
            // a pick — and an in-place editing session — names the
            // column.
            let item = match cell.kind {
                TableCellKind::ColumnLabel | TableCellKind::Spanner => Some(u32::from(cell.col)),
                _ => cell.kind.item(),
            };
            if let Some(item) = item {
                scene.push_pick_scope(&item_scope(item));
            }
            let draw_run = match wrapped {
                Some(run) => run,
                None => text.natural_ref(),
            };
            // Retain a markdown cell's placement so an in-place editor
            // can find the very layout on screen, exactly as the plot
            // chrome's labels do.
            if let CellTextRef::Rich(run) = &draw_run {
                scene.record_rich_label(
                    run,
                    crate::text::rich::rich_text_to_device(
                        run,
                        x,
                        y,
                        crate::text::rich::RichAnchor {
                            h: crate::text::rich::HAnchor::Left,
                            v: crate::text::rich::VAnchor::Top,
                        },
                        transform,
                    ),
                );
            }
            let draw = |scene: &mut dyn SceneBuilder| {
                draw_run.draw(
                    scene,
                    x,
                    y,
                    &crate::brush::Brush::Solid(cell.color),
                    cell.outline.as_ref(),
                    transform,
                    PickId::Skip,
                );
            };
            // The cell's own rect bounds the layer's clip, inflated by
            // the effect's reach inside `wrap`.
            match &cell.filter {
                Some(filter) => filter.wrap(scene, rect, draw),
                None => draw(scene),
            }
            if item.is_some() {
                scene.pop_pick_scope();
            }
            scene.pop_pick_scope();
            if self.anatomy_chrome {
                scene.pop_pick_scope();
            }
        }

        scene.pop_pick_scope();
        scene.pop_pick_scope();
    }

    /// Draw the themed rules, resolved per grid edge rather than as
    /// full-extent lines. Every cell kind belongs to a rule region;
    /// an edge between two cells of one region is claimed by that
    /// region's interior rule, and an edge where regions meet — or a
    /// region meets a void or the table edge — by the facing frame
    /// sides, so blocks box themselves wherever the caller placed
    /// them and a spanner's interior carries no column rule. Body
    /// separators draw before the region frames and cell borders:
    /// where two claims coincide, the more specific one wins — the
    /// same stacking a scrolling body behind a fixed header
    /// requires. Horizontal segments translate by the block their
    /// solved `y` falls in; vertical ones split at the block
    /// boundaries, so an all-table frame boxes each block separately
    /// when the blocks draw apart.
    fn draw_rules(
        &self,
        scene: &mut dyn SceneBuilder,
        solved: &SolvedTable,
        anchors: &BlockAnchors,
        table_theme: &TableTheme,
        theme: &Theme,
        dpi: f64,
    ) {
        if solved.bounding_box().is_none() {
            return;
        }
        let pt_to_px = dpi / 72.0;
        let half_gap = table_theme.spanner_gap.resolve(
            root_text_pt(theme),
            crate::plot::theme::LengthAnchors::from_theme(theme),
        ) * pt_to_px
            / 2.0;
        // The rect a cell's border claims sit on. Region boxes and
        // bounding extents keep the full track rects: a spanner's gap
        // trims its own claims, never the blocks' inference extents
        // or the row-group separator's reach.
        let claim_rects: Vec<Rect> = solved
            .cells
            .iter()
            .map(|c| claim_rect(c, half_gap))
            .collect();

        // Every rule position resolves at most once per draw: the
        // theme cascade behind a position walks its region lineage,
        // and the edge walk below asks for the same few positions on
        // every segment.
        struct RuleInfo {
            rule: crate::plot::theme::ResolvedRule,
            width_px: f64,
            double: bool,
        }
        let rule_slot = |pos: RulePosition| -> usize {
            let (region, slot) = match pos {
                RulePosition::Frame(region, side) => (region, side.index()),
                RulePosition::Interior(region, InteriorOrientation::Horizontal) => (region, 4),
                RulePosition::Interior(region, InteriorOrientation::Vertical) => (region, 5),
            };
            region as usize * 6 + slot
        };
        let rule_cache: Vec<std::cell::OnceCell<Option<RuleInfo>>> = (0..RuleRegion::COUNT * 6)
            .map(|_| std::cell::OnceCell::new())
            .collect();
        let rule_info = |pos: RulePosition| -> Option<&RuleInfo> {
            rule_cache[rule_slot(pos)]
                .get_or_init(|| {
                    table_theme.resolved_rule(pos, theme).map(|rule| RuleInfo {
                        width_px: rule.linewidth_pt.resolve(
                            crate::plot::theme::DEFAULT_LINEWIDTH_PT,
                            crate::plot::theme::LengthAnchors::from_theme(theme),
                        ) * pt_to_px,
                        double: rule.style == crate::plot::theme::LineStyle::Double,
                        rule,
                    })
                })
                .as_ref()
        };

        let draw_rule = |scene: &mut dyn SceneBuilder,
                         position: RulePosition,
                         from: crate::geometry::Point,
                         to: crate::geometry::Point| {
            let Some(RuleInfo { rule, width_px, .. }) = rule_info(position) else {
                return;
            };
            let width_px = *width_px;
            if width_px <= 0.0 {
                return;
            }
            // Butt caps and miter joins, matching cell borders: square
            // ends that don't poke past the edge.
            let stroke = Stroke::new(width_px)
                .with_caps(crate::stroke::Cap::Butt)
                .with_join(crate::stroke::Join::Miter);
            let brush = crate::brush::Brush::Solid(rule.color.resolve(&theme.palette));
            let line_style = rule.style;
            // A double rule strokes twice at ±⅓ of its width along
            // the edge's normal.
            let (dx, dy) = (to.x - from.x, to.y - from.y);
            let len = dx.hypot(dy);
            if len == 0.0 {
                return;
            }
            let (nx, ny) = (-dy / len, dx / len);
            scene.push_pick_scope(&part_scope(PlotPart::TableRule));
            for (sub_w, off) in line_style.substrokes(width_px) {
                let mut stroke = stroke.clone();
                stroke.width = sub_w;
                if let Some(pattern) = rule
                    .linetype
                    .as_ref()
                    .filter(|p| crate::linetype::is_marker_free(p))
                {
                    if let Some(dashes) = crate::linetype::to_kurbo_dashes(pattern, sub_w) {
                        stroke = stroke.with_dashes(0.0, dashes);
                    }
                }
                let mut path = crate::path::Path::new();
                path.move_to(crate::geometry::Point::new(
                    from.x + nx * off,
                    from.y + ny * off,
                ));
                path.line_to(crate::geometry::Point::new(
                    to.x + nx * off,
                    to.y + ny * off,
                ));
                scene.stroke(&stroke, Affine::IDENTITY, &brush, None, &path, PickId::Skip);
            }
            scene.pop_pick_scope();
        };

        // Resolve every grid edge to the single border that claims it.
        // Every cell kind belongs to a rule region (header, labels,
        // stub, body, footer); a region's interior rule claims edges
        // between its own cells, and its frame sides claim the edges
        // where it meets a different region, a void, or the table
        // edge — so blocks box themselves wherever the caller placed
        // them, and two regions meeting at an edge compete with their
        // facing sides. Cell borders participate anywhere a cell has
        // an edge, so a title can carry a rule-off line. A spanner's
        // interior carries no column rule because no cells abut there.
        //
        // Competition per segment: the wider claim wins; ties break
        // toward the more specific claimant — a cell border over a
        // region frame, the labels side over the body side, the
        // top/left cell over the bottom/right one.
        //
        // Tie-break ranks: lower wins at equal width. Cell borders
        // share the rank space with `RuleRegion::rank`, and every
        // region ranks 3 or above (asserted where the region table is
        // declared) — that is what puts any cell border ahead of any
        // region rule at equal width. A new cell rank must stay below
        // the lowest region rank.
        const LABELS_CELL: u8 = 0;
        const NEAR_CELL: u8 = 1; // the top/left cell of a body edge
        const FAR_CELL: u8 = 2; // the bottom/right cell

        /// What the winning claim on a segment draws.
        enum EdgeStyle {
            Rule(RulePosition),
            Cell {
                color: crate::color::Color,
                width_px: f64,
                linetype: Option<Arc<[crate::scales::value::LinetypeStep]>>,
                style: crate::plot::theme::LineStyle,
                kind: TableCellKind,
            },
        }

        let region_of = |kind: TableCellKind| -> RuleRegion {
            match kind {
                TableCellKind::Title | TableCellKind::Subtitle => RuleRegion::Header,
                TableCellKind::Spanner | TableCellKind::ColumnLabel | TableCellKind::StubHead => {
                    RuleRegion::Labels
                }
                TableCellKind::Stub { .. } | TableCellKind::StubRowGroup => RuleRegion::Stub,
                TableCellKind::Body { .. } | TableCellKind::RowGroup => RuleRegion::Body,
                // Summaries are their own region so the summary frame
                // boxes each run: a summary/summary edge is a
                // same-region interior and claims nothing. Grand
                // summaries nest one deeper.
                TableCellKind::Summary { .. } => RuleRegion::Summary,
                TableCellKind::GrandSummary { .. } => RuleRegion::GrandSummary,
                // Footnotes join the caption outside the body box,
                // matching gt's `<tfoot>`: the body's bottom rule
                // closes above them.
                TableCellKind::Footnote | TableCellKind::Caption => RuleRegion::Footer,
            }
        };
        // Tie ranks come from the region table — the gt attribution:
        // the subtitle → labels edge belongs to the labels block, the
        // stub | body edge to the stub, and the summary | grand
        // summary edge to the grand summary that marks it.
        let rank = RuleRegion::rank;

        let bbox = solved.bounding_box();

        // A cell's border claims are read from its resolved background
        // without the concrete defaults — a border exists only where
        // some theme layer or aesthetic set one.
        let border_of = |cell: &SolvedCell| {
            let bg = cell.background.as_ref()?;
            let colors = bg.side_colors();
            // A side without a color claims nothing — the per-side
            // form of the scalar "a border exists only where a color
            // is set".
            let mut widths = bg.side_widths_pt().map(|w| {
                w.map(|l| {
                    l.resolve(
                        crate::plot::theme::DEFAULT_LINEWIDTH_PT,
                        crate::plot::theme::LengthAnchors::from_theme(theme),
                    ) * pt_to_px
                })
                .unwrap_or(0.0)
            });
            for (w, c) in widths.iter_mut().zip(&colors) {
                if c.is_none() {
                    *w = 0.0;
                }
            }
            if widths.iter().all(|&w| w <= 0.0) {
                return None;
            }
            Some((
                widths,
                colors.map(|c| {
                    c.map(|c| c.resolve(&theme.palette))
                        .unwrap_or(crate::color::Color::TRANSPARENT)
                }),
                bg.side_linetypes(),
                bg.side_styles()
                    .map(|s| s.unwrap_or(crate::plot::theme::LineStyle::Single)),
            ))
        };
        let borders: Vec<_> = solved.cells.iter().map(border_of).collect();

        let rule_width = |pos: RulePosition| -> f64 { rule_info(pos).map_or(0.0, |r| r.width_px) };

        // Accumulate the winning claim per elementary segment.
        let mut best: Option<(f64, u8, EdgeStyle)>;
        macro_rules! consider {
            ($width:expr, $rank:expr, $style:expr $(,)?) => {
                let width = $width;
                if width > 0.0 {
                    let wins = match &best {
                        None => true,
                        Some((w, r, _)) => width > *w || (width == *w && $rank < *r),
                    };
                    if wins {
                        best = Some((width, $rank, $style));
                    }
                }
            };
        }

        // The labels and body blocks' bounding boxes, for classifying
        // voids (a spanner that doesn't cover every column): a void
        // strictly inside a block's box infers that block's region.
        let region_box = |region: RuleRegion| {
            solved
                .cells
                .iter()
                .filter(|c| region_of(c.kind) == region)
                .map(|c| c.rect)
                .reduce(|a, b| a.union(b))
        };
        let labels_box = region_box(RuleRegion::Labels);
        let stub_box = region_box(RuleRegion::Stub);
        let body_box = region_box(RuleRegion::Body);
        // The gridded extent the row-group separator spans.
        let gridded_box = [labels_box, stub_box, body_box]
            .into_iter()
            .flatten()
            .reduce(|a, b| a.union(b));

        // A row-group label's border claims run from its own left
        // edge to the gridded right edge — the reach of the band it
        // labels — so a stub-placed label styles the band's whole
        // edge, not only its own column's stretch of it. The claim
        // does not extend *left*: the columns there belong to outer
        // group labels, which a nested label's borders must not cut.
        let claim_x = |i: usize| {
            let r = &claim_rects[i];
            if matches!(
                solved.cells[i].kind,
                TableCellKind::RowGroup | TableCellKind::StubRowGroup
            ) {
                gridded_box.map_or((r.x0, r.x1), |g| (r.x0.max(g.x0), g.x1))
            } else {
                (r.x0, r.x1)
            }
        };

        // Row-group boundaries, from the rows' group tags: a y where
        // two *different* groups meet — a group against ungrouped
        // rows (the heading above, an ungrouped stretch, the table's
        // end) carries no row-group rule. Keyed by the boundary's y
        // in bits — row tops are cell edges, so they appear verbatim
        // in the edge walk below.
        let mut row_tops: std::collections::HashMap<u16, f64> = std::collections::HashMap::new();
        for c in &solved.cells {
            row_tops
                .entry(c.row)
                .and_modify(|t| *t = t.min(c.rect.y0))
                .or_insert(c.rect.y0);
        }
        let tag = |row: u16| self.rows.get(row as usize).and_then(|r| r.group);
        let mut boundaries: std::collections::HashSet<u64> = std::collections::HashSet::new();
        for (&row, &top) in &row_tops {
            if row == 0 {
                continue;
            }
            if let (Some(above), Some(below)) = (tag(row - 1), tag(row)) {
                if above != below {
                    boundaries.insert(top.to_bits());
                }
            }
        }

        let mut h_segments: Vec<(EdgeStyle, f64, f64, f64)> = Vec::new();
        let mut v_segments: Vec<(EdgeStyle, f64, f64, f64)> = Vec::new();

        // Cells indexed by the coordinate each edge sits on, so an edge
        // reads its neighbours without scanning every cell. Keys fold
        // `-0.0` onto `0.0`, matching the `==` the edges compare with.
        let edge_key = |v: f64| (v + 0.0).to_bits();
        let index_edges = |edge: &dyn Fn(&Rect) -> f64| {
            let mut index: std::collections::HashMap<u64, Vec<usize>> =
                std::collections::HashMap::new();
            for (i, c) in solved.cells.iter().enumerate() {
                index.entry(edge_key(edge(&c.rect))).or_default().push(i);
            }
            index
        };
        let neighbours = |index: &std::collections::HashMap<u64, Vec<usize>>, at: f64| {
            index.get(&edge_key(at)).cloned().unwrap_or_default()
        };
        let by_bottom = index_edges(&|r| r.y1);
        let by_top = index_edges(&|r| r.y0);

        // Horizontal edges: every y where a cell starts or ends.
        let mut ys: Vec<f64> = solved
            .cells
            .iter()
            .flat_map(|c| [c.rect.y0, c.rect.y1])
            .collect();
        ys.sort_by(f64::total_cmp);
        ys.dedup();
        // The cells some horizontal edge passes through the interior
        // of — the rowspanned ones, the only cells a row-group
        // boundary can cut.
        let multi_row: Vec<Rect> = solved
            .cells
            .iter()
            .map(|c| c.rect)
            .filter(|r| {
                let k = ys.partition_point(|&y| y <= r.y0);
                ys.get(k).is_some_and(|&y| y < r.y1)
            })
            .collect();
        for &y in &ys {
            let above = neighbours(&by_bottom, y);
            let below = neighbours(&by_top, y);
            if above.is_empty() && below.is_empty() {
                continue;
            }
            let mut cuts: Vec<f64> = above
                .iter()
                .chain(&below)
                .flat_map(|&i| {
                    let (cx0, cx1) = claim_x(i);
                    [cx0, cx1]
                })
                .collect();
            // The whole-table box runs the full table width, whatever
            // the cells abutting it; a row-group boundary likewise
            // spans the gridded extent.
            let on_box_top = bbox.is_some_and(|b| y == b.y0);
            let on_box_bottom = bbox.is_some_and(|b| y == b.y1);
            if let Some(b) = bbox.filter(|_| on_box_top || on_box_bottom) {
                cuts.extend([b.x0, b.x1]);
            }
            let row_group_boundary = boundaries.contains(&y.to_bits());
            if row_group_boundary {
                if let Some(g) = gridded_box {
                    cuts.extend([g.x0, g.x1]);
                }
            }
            // The rowspanned cells a row-group boundary here would cut
            // through, gathered once per boundary rather than per
            // segment.
            let spanning: Vec<Rect> = if row_group_boundary {
                multi_row
                    .iter()
                    .filter(|r| r.y0 < y && y < r.y1)
                    .copied()
                    .collect()
            } else {
                Vec::new()
            };
            cuts.sort_by(f64::total_cmp);
            cuts.dedup();
            let mut above_sweep = CoverSweep::new(&above, &claim_x);
            let mut below_sweep = CoverSweep::new(&below, &claim_x);
            for w in cuts.windows(2) {
                let (x0, x1) = (w[0], w[1]);
                // The cells on each side covering this segment.
                let above = above_sweep.advance(x0);
                let below = below_sweep.advance(x0);
                // The region a segment side belongs to: the most
                // specific region among the covering cells, or the
                // inferred region for a void inside a block's band.
                let band_of = |cells: &[usize], infer: Option<RuleRegion>| {
                    cells
                        .iter()
                        .copied()
                        .map(|i| region_of(solved.cells[i].kind))
                        .min_by_key(|&r| rank(r))
                        .or(infer)
                };
                // A void strictly inside a block's box infers that
                // block's region; the direction-aware comparisons
                // keep the void *outside* the box from inferring
                // anything.
                let infer_h = |b: &Option<Rect>, region: RuleRegion, above: bool| {
                    b.filter(|bb| {
                        let in_y = if above {
                            y > bb.y0 && y <= bb.y1
                        } else {
                            y >= bb.y0 && y < bb.y1
                        };
                        in_y && x0 >= bb.x0 && x1 <= bb.x1
                    })
                    .map(|_| region)
                };
                let above_region = band_of(
                    above,
                    infer_h(&labels_box, RuleRegion::Labels, true)
                        .or_else(|| infer_h(&body_box, RuleRegion::Body, true)),
                );
                let below_region = band_of(
                    below,
                    infer_h(&labels_box, RuleRegion::Labels, false)
                        .or_else(|| infer_h(&body_box, RuleRegion::Body, false)),
                );

                best = None;
                // The row-group separator claims every segment of a
                // tag boundary, across the gridded width — whatever
                // labels the group, and wherever the label sits —
                // except where a rowspanned cell crosses the boundary:
                // no rule draws through a cell's interior, so an
                // outer group label spanning several inner groups is
                // cut only where it actually ends. Claimed first so
                // it wins ties over the interior rule it pre-empts.
                let in_cell_interior = spanning.iter().any(|r| r.x0 <= x0 && r.x1 >= x1);
                const ROW_GROUP: RulePosition =
                    RulePosition::Interior(RuleRegion::RowGroup, InteriorOrientation::Horizontal);
                if row_group_boundary
                    && !in_cell_interior
                    && gridded_box.is_some_and(|g| x0 >= g.x0 && x1 <= g.x1)
                {
                    consider!(
                        rule_width(ROW_GROUP),
                        RuleRegion::RowGroup.rank(),
                        EdgeStyle::Rule(ROW_GROUP),
                    );
                }
                // Same region on both sides: the region's interior
                // rule. A boundary: each side's facing frame side.
                match (above_region, below_region) {
                    (Some(a), Some(b)) if a == b => {
                        consider!(
                            rule_width(RulePosition::Interior(a, InteriorOrientation::Horizontal)),
                            rank(a),
                            EdgeStyle::Rule(RulePosition::Interior(
                                a,
                                InteriorOrientation::Horizontal
                            )),
                        );
                    }
                    (a, b) => {
                        for (region, side, facing) in [
                            a.map(|r| (r, FrameSide::Bottom, b)),
                            b.map(|r| (r, FrameSide::Top, a)),
                        ]
                        .into_iter()
                        .flatten()
                        {
                            // A region inside the body participates
                            // only in rules internal to the full body
                            // region: facing any region of the body —
                            // body itself or one of its descendants —
                            // its frame claims; facing the edge of the
                            // body, the claim delegates to the body's
                            // frame, so the box closes with the body's
                            // own border.
                            let (region, tie_rank) = if region.frame_within_body() {
                                match facing {
                                    Some(f) if f.is_within_body() => (region, rank(region)),
                                    _ => (RuleRegion::Body, rank(RuleRegion::Body)),
                                }
                            } else {
                                (region, rank(region))
                            };
                            consider!(
                                rule_width(RulePosition::Frame(region, side)),
                                tie_rank,
                                EdgeStyle::Rule(RulePosition::Frame(region, side)),
                            );
                        }
                    }
                }
                // The whole-table box's top and bottom edges, within
                // the box's own extent.
                if (on_box_top || on_box_bottom) && bbox.is_some_and(|b| x0 >= b.x0 && x1 <= b.x1) {
                    let side = if on_box_top {
                        FrameSide::Top
                    } else {
                        FrameSide::Bottom
                    };
                    consider!(
                        rule_width(RulePosition::Frame(RuleRegion::All, side)),
                        rank(RuleRegion::All),
                        EdgeStyle::Rule(RulePosition::Frame(RuleRegion::All, side)),
                    );
                }
                // The adjacent cells' border claims, bottom side of
                // the cells above and top side of the cells below.
                for &i in above {
                    if let Some((widths, colors, linetypes, styles)) = &borders[i] {
                        let kind = solved.cells[i].kind;
                        let rank = if region_of(kind) == RuleRegion::Labels {
                            LABELS_CELL
                        } else {
                            NEAR_CELL
                        };
                        consider!(
                            widths[2],
                            rank,
                            EdgeStyle::Cell {
                                color: colors[2],
                                width_px: widths[2],
                                linetype: linetypes[2].clone(),
                                style: styles[2],
                                kind,
                            },
                        );
                    }
                }
                for &i in below {
                    if let Some((widths, colors, linetypes, styles)) = &borders[i] {
                        let kind = solved.cells[i].kind;
                        let rank = if region_of(kind) == RuleRegion::Labels {
                            LABELS_CELL
                        } else {
                            FAR_CELL
                        };
                        consider!(
                            widths[0],
                            rank,
                            EdgeStyle::Cell {
                                color: colors[0],
                                width_px: widths[0],
                                linetype: linetypes[0].clone(),
                                style: styles[0],
                                kind,
                            },
                        );
                    }
                }
                if let Some((_, _, style)) = best.take() {
                    h_segments.push((style, y, x0, x1));
                }
            }
        }

        // Vertical edges, symmetrically; every interior vertical edge
        // between two gridded cells is a column separator. The walk
        // uses the track rects, not the claim rects: `spanner_gap`
        // trims horizontal strokes only, and the inset spanner edges
        // would otherwise spawn spurious interior column rules.
        let track_rects: Vec<Rect> = solved.cells.iter().map(|c| c.rect).collect();
        // The right edges of the stub columns, keyed by bits. A
        // summary cell sitting in a stub column is summary region, so
        // the stub | body edge inside a summary run is a same-region
        // interior and the stub's separator would stop at the run;
        // these edges re-claim it there.
        let stub_rights: std::collections::HashSet<u64> = solved
            .cells
            .iter()
            .filter(|c| {
                matches!(
                    c.kind,
                    TableCellKind::Stub { .. }
                        | TableCellKind::StubRowGroup
                        | TableCellKind::StubHead
                )
            })
            .map(|c| c.rect.x1.to_bits())
            .collect();
        let mut xs: Vec<f64> = track_rects.iter().flat_map(|r| [r.x0, r.x1]).collect();
        xs.sort_by(f64::total_cmp);
        xs.dedup();
        let by_right = index_edges(&|r| r.x1);
        let by_left = index_edges(&|r| r.x0);
        for &x in &xs {
            let left = neighbours(&by_right, x);
            let right = neighbours(&by_left, x);
            if left.is_empty() && right.is_empty() {
                continue;
            }
            let mut cuts: Vec<f64> = left
                .iter()
                .chain(&right)
                .flat_map(|&i| [track_rects[i].y0, track_rects[i].y1])
                .collect();
            // The whole-table box's left and right edges, full height.
            let on_box_left = bbox.is_some_and(|b| x == b.x0);
            let on_box_right = bbox.is_some_and(|b| x == b.x1);
            if let Some(b) = bbox.filter(|_| on_box_left || on_box_right) {
                cuts.extend([b.y0, b.y1]);
            }
            cuts.sort_by(f64::total_cmp);
            cuts.dedup();
            let track_y = |i: usize| (track_rects[i].y0, track_rects[i].y1);
            let mut left_sweep = CoverSweep::new(&left, &track_y);
            let mut right_sweep = CoverSweep::new(&right, &track_y);
            for w in cuts.windows(2) {
                let (y0, y1) = (w[0], w[1]);
                let left = left_sweep.advance(y0);
                let right = right_sweep.advance(y0);
                let band_of = |cells: &[usize], infer: Option<RuleRegion>| {
                    cells
                        .iter()
                        .copied()
                        .map(|i| region_of(solved.cells[i].kind))
                        .min_by_key(|&r| rank(r))
                        .or(infer)
                };
                // A void strictly inside a block's box infers that
                // block's region, direction-aware as on the
                // horizontal pass.
                let infer_v = |b: &Option<Rect>, region: RuleRegion, left: bool| {
                    b.filter(|bb| {
                        let in_x = if left {
                            x > bb.x0 && x <= bb.x1
                        } else {
                            x >= bb.x0 && x < bb.x1
                        };
                        in_x && y0 >= bb.y0 && y1 <= bb.y1
                    })
                    .map(|_| region)
                };
                let left_region = band_of(
                    left,
                    infer_v(&labels_box, RuleRegion::Labels, true)
                        .or_else(|| infer_v(&body_box, RuleRegion::Body, true)),
                );
                let right_region = band_of(
                    right,
                    infer_v(&labels_box, RuleRegion::Labels, false)
                        .or_else(|| infer_v(&body_box, RuleRegion::Body, false)),
                );

                best = None;
                // The stub separator runs through a summary or grand
                // summary run: the edge is a same-region interior
                // there (the run's stub-column cell is summary region),
                // so the stub's frame right side re-claims it.
                if stub_rights.contains(&x.to_bits())
                    && matches!(left_region, Some(r) if r.frame_within_body())
                    && left_region == right_region
                {
                    consider!(
                        rule_width(RulePosition::Frame(RuleRegion::Stub, FrameSide::Right)),
                        rank(RuleRegion::Stub),
                        EdgeStyle::Rule(RulePosition::Frame(RuleRegion::Stub, FrameSide::Right)),
                    );
                }
                match (left_region, right_region) {
                    (Some(a), Some(b)) if a == b => {
                        consider!(
                            rule_width(RulePosition::Interior(a, InteriorOrientation::Vertical)),
                            rank(a),
                            EdgeStyle::Rule(RulePosition::Interior(
                                a,
                                InteriorOrientation::Vertical
                            )),
                        );
                    }
                    (a, b) => {
                        for (region, side) in [
                            a.map(|r| (r, FrameSide::Right)),
                            b.map(|r| (r, FrameSide::Left)),
                        ]
                        .into_iter()
                        .flatten()
                        {
                            consider!(
                                rule_width(RulePosition::Frame(region, side)),
                                rank(region),
                                EdgeStyle::Rule(RulePosition::Frame(region, side)),
                            );
                        }
                    }
                }
                if (on_box_left || on_box_right) && bbox.is_some_and(|b| y0 >= b.y0 && y1 <= b.y1) {
                    let side = if on_box_left {
                        FrameSide::Left
                    } else {
                        FrameSide::Right
                    };
                    consider!(
                        rule_width(RulePosition::Frame(RuleRegion::All, side)),
                        rank(RuleRegion::All),
                        EdgeStyle::Rule(RulePosition::Frame(RuleRegion::All, side)),
                    );
                }
                // Right side of the left cells, left side of the
                // right cells.
                for &i in left {
                    if let Some((widths, colors, linetypes, styles)) = &borders[i] {
                        let kind = solved.cells[i].kind;
                        let rank = if region_of(kind) == RuleRegion::Labels {
                            LABELS_CELL
                        } else {
                            NEAR_CELL
                        };
                        consider!(
                            widths[1],
                            rank,
                            EdgeStyle::Cell {
                                color: colors[1],
                                width_px: widths[1],
                                linetype: linetypes[1].clone(),
                                style: styles[1],
                                kind,
                            },
                        );
                    }
                }
                for &i in right {
                    if let Some((widths, colors, linetypes, styles)) = &borders[i] {
                        let kind = solved.cells[i].kind;
                        let rank = if region_of(kind) == RuleRegion::Labels {
                            LABELS_CELL
                        } else {
                            FAR_CELL
                        };
                        consider!(
                            widths[3],
                            rank,
                            EdgeStyle::Cell {
                                color: colors[3],
                                width_px: widths[3],
                                linetype: linetypes[3].clone(),
                                style: styles[3],
                                kind,
                            },
                        );
                    }
                }
                if let Some((_, _, style)) = best.take() {
                    v_segments.push((style, x, y0, y1));
                }
            }
        }

        // Merge contiguous collinear segments drawn identically.
        let same_style = |a: &EdgeStyle, b: &EdgeStyle| match (a, b) {
            (EdgeStyle::Rule(p), EdgeStyle::Rule(q)) => p == q,
            (
                EdgeStyle::Cell {
                    color: c1,
                    width_px: w1,
                    linetype: l1,
                    style: s1,
                    kind: k1,
                },
                EdgeStyle::Cell {
                    color: c2,
                    width_px: w2,
                    linetype: l2,
                    style: s2,
                    kind: k2,
                },
            ) => {
                c1 == c2
                    && w1 == w2
                    && s1 == s2
                    && k1 == k2
                    && match (l1, l2) {
                        (None, None) => true,
                        (Some(a), Some(b)) => a == b,
                        _ => false,
                    }
            }
            _ => false,
        };
        let mut h_merged: Vec<(EdgeStyle, f64, f64, f64)> = Vec::new();
        h_segments.sort_by_key(|e| (e.1.to_bits(), e.2.to_bits()));
        for (style, y, x0, x1) in h_segments {
            match h_merged.last_mut() {
                Some((s, yy, _, ex1)) if same_style(s, &style) && *yy == y && *ex1 == x0 => {
                    *ex1 = x1
                }
                _ => h_merged.push((style, y, x0, x1)),
            }
        }
        v_segments.sort_by_key(|e| (e.1.to_bits(), e.2.to_bits()));
        let mut v_merged: Vec<(EdgeStyle, f64, f64, f64)> = Vec::new();
        for (style, x, y0, y1) in v_segments {
            match v_merged.last_mut() {
                Some((s, xx, _, ey1)) if same_style(s, &style) && *xx == x && *ey1 == y0 => {
                    *ey1 = y1
                }
                _ => v_merged.push((style, x, y0, y1)),
            }
        }

        // Rules first — body separators, then the fixed chrome — with
        // cell borders on top.
        #[allow(clippy::too_many_arguments)]
        let draw_cell = |scene: &mut dyn SceneBuilder,
                         color: crate::color::Color,
                         width_px: f64,
                         linetype: &Option<Arc<[crate::scales::value::LinetypeStep]>>,
                         line_style: crate::plot::theme::LineStyle,
                         kind: TableCellKind,
                         from: crate::geometry::Point,
                         to: crate::geometry::Point| {
            // Butt caps and miter joins, matching the markdown block
            // border: square ends that don't poke past the cell edge.
            let base = Stroke::new(width_px)
                .with_caps(crate::stroke::Cap::Butt)
                .with_join(crate::stroke::Join::Miter);
            let (dx, dy) = (to.x - from.x, to.y - from.y);
            let len = dx.hypot(dy);
            if len == 0.0 {
                return;
            }
            let (nx, ny) = (-dy / len, dx / len);
            scene.push_pick_scope(&part_scope(kind.part()));
            for (sub_w, off) in line_style.substrokes(width_px) {
                let mut stroke = base.clone();
                stroke.width = sub_w;
                if let Some(pattern) = linetype
                    .as_ref()
                    .filter(|p| crate::linetype::is_marker_free(p))
                {
                    if let Some(dashes) = crate::linetype::to_kurbo_dashes(pattern, sub_w) {
                        stroke = stroke.with_dashes(0.0, dashes);
                    }
                }
                let mut path = crate::path::Path::new();
                path.move_to(crate::geometry::Point::new(
                    from.x + nx * off,
                    from.y + ny * off,
                ));
                path.line_to(crate::geometry::Point::new(
                    to.x + nx * off,
                    to.y + ny * off,
                ));
                scene.stroke(
                    &stroke,
                    Affine::IDENTITY,
                    &crate::brush::Brush::Solid(color),
                    None,
                    &path,
                    PickId::Skip,
                );
            }
            scene.pop_pick_scope();
        };
        let emit = |scene: &mut dyn SceneBuilder,
                    style: &EdgeStyle,
                    from: crate::geometry::Point,
                    to: crate::geometry::Point| match style {
            EdgeStyle::Rule(pos) => draw_rule(scene, *pos, from, to),
            EdgeStyle::Cell {
                color,
                width_px,
                linetype,
                style,
                kind,
            } => draw_cell(scene, *color, *width_px, linetype, *style, *kind, from, to),
        };
        // Horizontal interiors first, then verticals, then frames in
        // ascending rank — the region table's one ordering — with
        // cell borders on top.
        let rule_order = |style: &EdgeStyle| -> u8 {
            match style {
                EdgeStyle::Rule(RulePosition::Interior(_, InteriorOrientation::Horizontal)) => 0,
                EdgeStyle::Rule(RulePosition::Interior(_, InteriorOrientation::Vertical)) => 1,
                EdgeStyle::Rule(RulePosition::Frame(region, _)) => 2 + region.rank(),
                EdgeStyle::Cell { .. } => u8::MAX,
            }
        };
        let mut ordered: Vec<(&EdgeStyle, crate::geometry::Point, crate::geometry::Point)> =
            Vec::new();
        for (style, y, x0, x1) in &h_merged {
            let off = anchors.h_offset(*y);
            ordered.push((
                style,
                crate::geometry::Point::new(x0 + off.x, y + off.y),
                crate::geometry::Point::new(x1 + off.x, y + off.y),
            ));
        }
        for (style, x, y0, y1) in &v_merged {
            for (py0, py1, off) in anchors.v_pieces(*y0, *y1) {
                ordered.push((
                    style,
                    crate::geometry::Point::new(x + off.x, py0 + off.y),
                    crate::geometry::Point::new(x + off.x, py1 + off.y),
                ));
            }
        }
        // Intersections follow CSS's border-collapse precedence: the
        // wider border wins the crossing, a double border beats a
        // solid one of the same width, and the loser is clipped at
        // the winner's band rather than painting through it — so a
        // grand summary's double rule cuts through the stub
        // separator instead of being crossed by it.
        let info = |style: &EdgeStyle| -> (f64, bool) {
            match style {
                EdgeStyle::Rule(pos) => {
                    rule_info(*pos).map_or((0.0, false), |r| (r.width_px, r.double))
                }
                EdgeStyle::Cell {
                    width_px, style, ..
                } => (*width_px, *style == crate::plot::theme::LineStyle::Double),
            }
        };
        let infos: Vec<(f64, bool)> = ordered.iter().map(|(style, _, _)| info(style)).collect();
        // Whether a crossing segment of width `ow` beats one of width
        // `w`: strictly wider, or double against solid at the same
        // width.
        let beats = |ow: f64, odouble: bool, w: f64, double: bool| {
            ow > w + 1e-9 || ((ow - w).abs() <= 1e-9 && odouble && !double)
        };
        // Each orientation's segments grouped by exact stroke strength,
        // each group sorted along the axis it crosses at: a segment
        // consults only the groups that beat it, and within one only
        // the members near enough to band it. Tables carry a handful
        // of distinct strengths, so this is near linear in segments.
        struct Crossers {
            width: f64,
            double: bool,
            /// `(crossing coordinate, extent lo, extent hi)`, sorted by
            /// the crossing coordinate.
            members: Vec<(f64, f64, f64)>,
        }
        let mut h_crossers: Vec<Crossers> = Vec::new();
        let mut v_crossers: Vec<Crossers> = Vec::new();
        for ((_, from, to), &(w, double)) in ordered.iter().zip(&infos) {
            let (groups, member) = if from.x == to.x {
                (
                    &mut v_crossers,
                    (from.x, from.y.min(to.y), from.y.max(to.y)),
                )
            } else {
                (
                    &mut h_crossers,
                    (from.y, from.x.min(to.x), from.x.max(to.x)),
                )
            };
            match groups
                .iter_mut()
                .find(|g| g.width.to_bits() == w.to_bits() && g.double == double)
            {
                Some(g) => g.members.push(member),
                None => groups.push(Crossers {
                    width: w,
                    double,
                    members: vec![member],
                }),
            }
        }
        for g in h_crossers.iter_mut().chain(v_crossers.iter_mut()) {
            g.members.sort_by(|a, b| a.0.total_cmp(&b.0));
        }
        let mut clipped: Vec<(&EdgeStyle, crate::geometry::Point, crate::geometry::Point)> =
            Vec::new();
        let mut bands: Vec<(f64, f64)> = Vec::new();
        for ((style, from, to), &(w, double)) in ordered.iter().zip(&infos) {
            let vertical = from.x == to.x;
            let (lo, hi) = if vertical {
                (from.y.min(to.y), from.y.max(to.y))
            } else {
                (from.x.min(to.x), from.x.max(to.x))
            };
            // The position this segment sits at across its length.
            let at = if vertical { from.x } else { from.y };
            // The bands where a stronger crossing segment covers this
            // one. A member whose band ends at or before `lo`, or starts
            // at or after `hi`, clips nothing, so the window skips it.
            bands.clear();
            let crossers = if vertical { &h_crossers } else { &v_crossers };
            for g in crossers
                .iter()
                .filter(|g| beats(g.width, g.double, w, double))
            {
                let half = g.width / 2.0;
                let first = g.members.partition_point(|m| m.0 + half <= lo);
                for &(c, e0, e1) in g.members[first..].iter().take_while(|m| m.0 - half < hi) {
                    if at > e0 && at < e1 {
                        bands.push((c - half, c + half));
                    }
                }
            }
            bands.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut cur = lo;
            let mut push_piece = |a: f64, b: f64| {
                let (from, to) = if vertical {
                    (
                        crate::geometry::Point::new(from.x, a),
                        crate::geometry::Point::new(to.x, b),
                    )
                } else {
                    (
                        crate::geometry::Point::new(a, from.y),
                        crate::geometry::Point::new(b, to.y),
                    )
                };
                clipped.push((style, from, to));
            };
            for &(b0, b1) in &bands {
                // A band outside the segment clips nothing.
                if b1 <= lo || b0 >= hi {
                    continue;
                }
                let (b0, b1) = (b0.max(lo), b1.min(hi));
                if b0 > cur {
                    push_piece(cur, b0);
                }
                cur = cur.max(b1);
            }
            if cur < hi {
                push_piece(cur, hi);
            }
        }

        clipped.sort_by_key(|(style, _, _)| rule_order(style));
        for (style, from, to) in &clipped {
            emit(scene, style, *from, *to);
        }
    }

    /// The top edge of the solved cells matching `keep`.
    fn block_top(solved: &SolvedTable, keep: impl Fn(TableCellKind) -> bool) -> Option<f64> {
        solved
            .cells
            .iter()
            .filter(|c| keep(c.kind))
            .map(|c| c.rect.y0)
            .reduce(f64::min)
    }

    /// The bottom edge of the solved cells matching `keep`.
    fn block_bottom(solved: &SolvedTable, keep: impl Fn(TableCellKind) -> bool) -> Option<f64> {
        solved
            .cells
            .iter()
            .filter(|c| keep(c.kind))
            .map(|c| c.rect.y1)
            .reduce(f64::max)
    }

    /// Build the inner grid from the positioned cells: column tracks
    /// from the columns' width blessings, `Auto` everywhere else, one
    /// measured leaf per cell.
    fn build_grid(
        &self,
        theme: &Theme,
        registry: &crate::plot::scale::ScaleRegistry,
        dpi: f64,
        images: &Arc<crate::image_registry::ImageRegistry>,
    ) -> InnerGrid {
        let (n_rows, n_cols) = self.grid_shape();
        let root_pt = root_text_pt(theme);

        let col_tracks: Vec<Track> = (0..n_cols as usize)
            .map(
                |c| match self.columns.get(c).and_then(|col| col.width.clone()) {
                    Some(ColumnWidth::Extent(w)) => Track::Fixed(w),
                    Some(ColumnWidth::Fr(f)) => Track::Fr(f),
                    None => Track::Auto,
                },
            )
            .collect();
        let row_tracks = vec![Track::Auto; n_rows as usize];

        let cells = &self.cells;
        let body_cols = body_column_ordinals(cells, n_cols as usize);
        let mut grid = Grid::new(col_tracks, row_tracks);
        let mut entries = Vec::with_capacity(cells.len());
        for (i, spec) in cells.iter().enumerate() {
            let id = CellId(i as u64 + 1);
            let body_col = body_cols
                .get(spec.col as usize)
                .copied()
                .unwrap_or(spec.col as usize);
            let styled = spec.shape(
                theme,
                registry,
                root_pt,
                dpi,
                images,
                body_col,
                self.rows.get(spec.row as usize).and_then(|row| row.parity),
                self.label_editing,
            );
            let measure = CellMeasure {
                text: styled.text.clone(),
                padding_px: styled.padding_px,
                align: styled.align,
                angle: styled.angle,
            };
            grid.place_mut(
                Placement::at(spec.row + 1, spec.col + 1).span(spec.row_span, spec.col_span),
                Cell::measured(measure).id(id),
            );
            entries.push((id, styled));
        }
        InnerGrid {
            grid,
            entries,
            natural: std::cell::Cell::new(None),
            layouts: std::cell::RefCell::new(Vec::new()),
        }
    }
}

/// What a cell is, structurally. Decides which theme layer styles it
/// and which pick part it reports — a column label is a `ColumnLabel`
/// cell, not "whatever is in row 0". Defined in `agalma` with the
/// table theme, re-exported here.
pub use agalma::theme::TableCellKind;

/// The free-text slots of a table — the cells that read as titles
/// rather than as data, addressable for in-place label editing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableTextSlot {
    /// The table's title.
    Title,
    /// The table's subtitle.
    Subtitle,
    /// The table's caption.
    Caption,
    /// A footnote.
    Footnote,
    /// The corner cell above the stub column.
    StubHead,
}

impl TableTextSlot {
    /// True when a cell of `kind` fills this slot.
    fn matches(&self, kind: &TableCellKind) -> bool {
        matches!(
            (self, kind),
            (Self::Title, TableCellKind::Title)
                | (Self::Subtitle, TableCellKind::Subtitle)
                | (Self::Caption, TableCellKind::Caption)
                | (Self::Footnote, TableCellKind::Footnote)
                | (Self::StubHead, TableCellKind::StubHead)
        )
    }
}

/// Pick reporting for [`TableCellKind`]. The kind enum lives in
/// `agalma`, which cannot name [`PlotPart`], so the mapping rides on
/// an extension trait.
pub(crate) trait TableCellKindPick {
    /// The pick part this cell reports.
    fn part(&self) -> PlotPart;
    /// The pick item ordinal for body, stub, summary and grand summary
    /// cells — the 0-based row ordinal within its section. Heading,
    /// row-group and free-text cells carry no item.
    fn item(&self) -> Option<u32>;
}

impl TableCellKindPick for TableCellKind {
    fn part(&self) -> PlotPart {
        match self {
            TableCellKind::Title => PlotPart::TableTitle,
            TableCellKind::Subtitle => PlotPart::TableSubtitle,
            TableCellKind::Caption => PlotPart::TableCaption,
            TableCellKind::Spanner => PlotPart::TableSpanner,
            TableCellKind::ColumnLabel => PlotPart::TableColumnLabel,
            TableCellKind::StubHead => PlotPart::TableStubHead,
            TableCellKind::Stub { .. } => PlotPart::TableStub,
            TableCellKind::Body { .. } => PlotPart::TableCell,
            TableCellKind::RowGroup | TableCellKind::StubRowGroup => PlotPart::TableRowGroup,
            TableCellKind::Summary { .. } => PlotPart::TableSummary,
            TableCellKind::GrandSummary { .. } => PlotPart::TableGrandSummary,
            TableCellKind::Footnote => PlotPart::TableFootnote,
        }
    }

    fn item(&self) -> Option<u32> {
        match self {
            TableCellKind::Stub { row }
            | TableCellKind::Body { row }
            | TableCellKind::Summary { row }
            | TableCellKind::GrandSummary { row } => Some(*row as u32),
            _ => None,
        }
    }
}

/// One cell of a [`Table`]: its grid position, its spans, its
/// structural kind, and its text. Positions are 0-based grid
/// coordinates; spans are in tracks. The caller arranges the grid —
/// hephaestus validates spans and overlaps but never rearranges.
#[derive(Debug, Clone)]
pub struct TableCell {
    /// The cell's text (plain string; markdown when the cell's theme
    /// element opts in).
    pub text: String,
    /// 0-based grid row of the cell's top edge.
    pub row: u16,
    /// 0-based grid column of the cell's left edge.
    pub col: u16,
    /// Rows the cell spans, at least 1.
    pub row_span: u16,
    /// Columns the cell spans, at least 1.
    pub col_span: u16,
    /// The cell's structural kind — decides its theme layer and pick
    /// part.
    pub kind: TableCellKind,
    /// Text alignment. `None` falls back to the theme's resolved
    /// alignment for the kind.
    pub align: Option<HAlign>,
    /// Per-cell aesthetic overrides. Each is a fixed
    /// ([`CellAesthetic::Fixed`]) or scale-mapped
    /// ([`CellAesthetic::Scaled`]) value for one [`TableCellAesthetic`]
    /// — the same layer, so the two mix freely, and a later binding of
    /// the same aesthetic wins. Sits above the structural theme.
    pub aesthetics: Vec<(TableCellAesthetic, CellAesthetic)>,
}

/// One aesthetic value of a cell: fixed or scale-mapped, mirroring the
/// plot side's constant-vs-mapped channel split.
#[derive(Debug, Clone)]
pub enum CellAesthetic {
    /// A fixed, output-space value — a [`Value::Color`] for the color
    /// aesthetics, a [`Value::Number`] (pt) for the size ones. Bypasses
    /// scales, like a `Raw(...)` channel on a geom.
    Fixed(Value),
    /// A value mapped through the scale registered under this name on
    /// the composition. Typically the cell's own value, but nothing
    /// ties it to the text — one cell can carry a row-mate's value, or
    /// every cell of a row the same one.
    Scaled(Value, String),
    /// A palette-relative [`ThemeColor`] set directly — the one binding
    /// that can carry a [`ThemeColor::Contrast`], so a cell's text (or
    /// fill) can pick its color against the cell's own backdrop. A
    /// contrast on `Fill` itself resolves against the palette's
    /// `paper` — the cell's own fill is the deepest backdrop the
    /// resolution knows about. Only the color aesthetics take a themed
    /// binding; one set on any other aesthetic contributes nothing.
    Themed(ThemeColor),
}

/// Resolve a family name to a one-entry [`FontFamilyEntry`] chain:
/// the CSS generic names map to generic families, anything else is a
/// named family.
fn parse_font_family(s: &str) -> Vec<FontFamilyEntry> {
    let generic = match s.to_ascii_lowercase().as_str() {
        "serif" => Some(GenericFamilyKind::Serif),
        "sans-serif" | "sans" => Some(GenericFamilyKind::SansSerif),
        "monospace" | "mono" => Some(GenericFamilyKind::Mono),
        "cursive" => Some(GenericFamilyKind::Cursive),
        "fantasy" => Some(GenericFamilyKind::Fantasy),
        "system-ui" => Some(GenericFamilyKind::SystemUi),
        _ => None,
    };
    vec![match generic {
        Some(kind) => FontFamilyEntry::Generic(kind),
        None => FontFamilyEntry::Named(s.to_string()),
    }]
}

/// Kebab-case font-width name → [`FontWidth`].
fn parse_font_width(s: &str) -> Option<FontWidth> {
    Some(match s.to_ascii_lowercase().as_str() {
        "ultra-condensed" => FontWidth::UltraCondensed,
        "extra-condensed" => FontWidth::ExtraCondensed,
        "condensed" => FontWidth::Condensed,
        "semi-condensed" => FontWidth::SemiCondensed,
        "normal" => FontWidth::Normal,
        "semi-expanded" => FontWidth::SemiExpanded,
        "expanded" => FontWidth::Expanded,
        "extra-expanded" => FontWidth::ExtraExpanded,
        "ultra-expanded" => FontWidth::UltraExpanded,
        _ => return None,
    })
}

/// Font-style name → [`FontStyle`]. Oblique is not covered: it is a
/// style plus an angle, which no single value carries.
fn parse_font_style(s: &str) -> Option<FontStyle> {
    Some(match s.to_ascii_lowercase().as_str() {
        "normal" => FontStyle::Normal,
        "italic" => FontStyle::Italic,
        _ => return None,
    })
}

/// Alignment name → [`HAlign`], with `left` / `right` as aliases.
fn parse_halign(s: &str) -> Option<HAlign> {
    Some(match s.to_ascii_lowercase().as_str() {
        "start" | "left" => HAlign::Start,
        "center" | "centre" => HAlign::Center,
        "end" | "right" => HAlign::End,
        "justify" => HAlign::Justify,
        _ => return None,
    })
}

/// Alignment name → [`VAlign`], with `center` / `centre` as aliases
/// of `middle`.
fn parse_valign(s: &str) -> Option<VAlign> {
    Some(match s.to_ascii_lowercase().as_str() {
        "top" => VAlign::Top,
        "middle" | "center" | "centre" => VAlign::Middle,
        "baseline" => VAlign::Baseline,
        "bottom" => VAlign::Bottom,
        _ => return None,
    })
}

/// An aesthetic of a cell that a [`CellAesthetic`] — fixed or scaled
/// — can drive. Covers the whole cell-level theme surface —
/// [`RectElement`] and the text-run fields of [`TextElement`] — keyed
/// by the value type each takes: colors for the colors, numbers for
/// sizes (pt, or multipliers where the theme field is relative) and
/// font weight, strings for the font axes and alignment, booleans for
/// decorations, a linetype for the border dash. A scaled binding needs
/// a scale producing that type.
///
/// Deliberately not covered: `margin` (a slot-level field the cell
/// draw path doesn't read — padding insets a cell instead), OpenType
/// features and variation axes (structured tag data no scale output
/// maps to), and oblique angles (a style plus a number — two values).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableCellAesthetic {
    // ── Background (RectElement) ──
    /// Background fill — color-producing scales.
    Fill,
    /// Background border color.
    BorderColor,
    /// Background border width — number-producing scales, in pt.
    /// Sets all four sides; a per-side variant overrides it on that
    /// side.
    BorderWidth,
    /// Top border width — number-producing scales, in pt.
    BorderWidthTop,
    /// Right border width — number-producing scales, in pt.
    BorderWidthRight,
    /// Bottom border width — number-producing scales, in pt.
    BorderWidthBottom,
    /// Left border width — number-producing scales, in pt.
    BorderWidthLeft,
    /// Background border dash — linetype-producing scales.
    BorderLinetype,
    /// Background corner radius — number-producing scales, in pt.
    CornerRadius,

    // ── Text (TextElement) ──
    /// Text color.
    Color,
    /// Text size — number-producing scales, in pt.
    TextSize,
    /// Text outline color.
    TextOutlineColor,
    /// Text outline width — number-producing scales, in pt.
    TextOutlineWidth,
    /// Font family — string-producing scales. The CSS generic names
    /// (`serif`, `sans-serif`, `monospace`, `cursive`, `fantasy`,
    /// `system-ui`) map to generic families; anything else is a named
    /// family.
    FontFamily,
    /// Font weight — number-producing scales, 1–1000.
    FontWeight,
    /// Font width — string-producing scales: kebab-case width names
    /// (`condensed`, `semi-expanded`, `normal`, …).
    FontWidth,
    /// Font style — string-producing scales: `normal` or `italic`.
    FontStyle,
    /// Line height — number-producing scales, as a multiplier of the
    /// resolved font size (`Rel` semantics).
    LineHeight,
    /// Letter spacing — number-producing scales, in em (`Rel`
    /// semantics).
    Tracking,
    /// Underline — boolean-producing values.
    Underline,
    /// Strikethrough — boolean-producing values.
    Strikethrough,
    /// Horizontal alignment — string-producing scales: `start` /
    /// `center` / `end` / `justify` (`left` / `right` accepted as
    /// aliases).
    Align,
    /// Vertical alignment — string-producing scales: `top` /
    /// `middle` / `baseline` / `bottom` (`center` accepted as an
    /// alias of `middle`). `Baseline` reads as `Top` in a cell, the
    /// same fallback rect-anchored chrome text uses.
    Valign,
}

impl TableCell {
    /// A single-track cell of `kind` at (`row`, `col`) holding `text`.
    pub fn new(kind: TableCellKind, row: u16, col: u16, text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            row,
            col,
            row_span: 1,
            col_span: 1,
            kind,
            align: None,
            aesthetics: Vec::new(),
        }
    }

    /// Set the cell's spans.
    pub fn span(mut self, row_span: u16, col_span: u16) -> Self {
        self.row_span = row_span;
        self.col_span = col_span;
        self
    }

    /// Set the cell's text alignment.
    pub fn align(mut self, align: HAlign) -> Self {
        self.align = Some(align);
        self
    }

    /// Set one aesthetic of the cell to a fixed, output-space value —
    /// bypassing scales, like a `Raw(...)` channel on a geom.
    pub fn fixed(mut self, aesthetic: TableCellAesthetic, value: impl Into<Value>) -> Self {
        self.aesthetics
            .push((aesthetic, CellAesthetic::Fixed(value.into())));
        self
    }

    /// Drive one aesthetic of the cell from `value`, mapped through
    /// the scale registered under `scale` on the composition.
    pub fn scaled(
        mut self,
        aesthetic: TableCellAesthetic,
        value: impl Into<Value>,
        scale: impl Into<String>,
    ) -> Self {
        self.aesthetics
            .push((aesthetic, CellAesthetic::Scaled(value.into(), scale.into())));
        self
    }

    /// Set one of the cell's color aesthetics to a palette-relative
    /// [`ThemeColor`]. The contrast-driven case:
    /// `.themed(TableCellAesthetic::Color, ThemeColor::contrast(ThemeColor::Ink, ThemeColor::Paper))`
    /// keeps the cell's text legible over its own — possibly scaled —
    /// fill. A themed binding on a non-color aesthetic applies
    /// nothing, the same as a wrongly-shaped value.
    pub fn themed(mut self, aesthetic: TableCellAesthetic, color: ThemeColor) -> Self {
        self.aesthetics
            .push((aesthetic, CellAesthetic::Themed(color)));
        self
    }

    /// The cell's aesthetics as one [`TableCellTheme`] layer: fixed
    /// values as given, scaled ones mapped through the registry,
    /// themed ones straight into their color slot. A scaled binding
    /// whose scale name isn't registered — or any binding whose value
    /// has the wrong shape for the aesthetic, a themed binding on a
    /// non-color aesthetic included — contributes nothing, the same
    /// as an unresolvable geom channel.
    fn aesthetics_override(
        &self,
        registry: &crate::plot::scale::ScaleRegistry,
    ) -> Option<TableCellTheme> {
        if self.aesthetics.is_empty() {
            return None;
        }
        let mut text = TextElement::default();
        let mut background = RectElement::default();
        let mut any = false;
        for (aesthetic, cell_value) in &self.aesthetics {
            // A themed binding speaks palette colors directly, so it
            // bypasses the `Value` machinery — and only the color
            // aesthetics have a `ThemeColor` slot to receive it.
            if let CellAesthetic::Themed(tc) = cell_value {
                let applied = match aesthetic {
                    TableCellAesthetic::Fill => {
                        background.fill = Some(tc.clone());
                        true
                    }
                    TableCellAesthetic::BorderColor => {
                        background.color = Some(tc.clone());
                        true
                    }
                    TableCellAesthetic::Color => {
                        text.color = Some(tc.clone());
                        true
                    }
                    TableCellAesthetic::TextOutlineColor => {
                        text.text_stroke = Some(tc.clone());
                        true
                    }
                    _ => false,
                };
                any |= applied;
                continue;
            }
            let mapped = match cell_value {
                CellAesthetic::Fixed(v) => v.clone(),
                CellAesthetic::Scaled(v, name) => match registry.get(name) {
                    Some(scale) => scale.map(v),
                    None => continue,
                },
                CellAesthetic::Themed(_) => unreachable!("handled above"),
            };
            let applied = match aesthetic {
                TableCellAesthetic::Fill => mapped.as_color().map(|c| {
                    background.fill = Some(ThemeColor::Fixed(c));
                }),
                TableCellAesthetic::BorderColor => mapped.as_color().map(|c| {
                    background.color = Some(ThemeColor::Fixed(c));
                }),
                TableCellAesthetic::BorderWidth => mapped.as_number().map(|pt| {
                    background.linewidth_pt = Some(Length::Abs(pt));
                }),
                TableCellAesthetic::BorderWidthTop
                | TableCellAesthetic::BorderWidthRight
                | TableCellAesthetic::BorderWidthBottom
                | TableCellAesthetic::BorderWidthLeft => mapped.as_number().map(|pt| {
                    let side = match aesthetic {
                        TableCellAesthetic::BorderWidthTop => 0,
                        TableCellAesthetic::BorderWidthRight => 1,
                        TableCellAesthetic::BorderWidthBottom => 2,
                        _ => 3,
                    };
                    let sides = background.border_widths_pt.get_or_insert([None; 4]);
                    sides[side] = Some(Length::Abs(pt));
                }),
                TableCellAesthetic::BorderLinetype => mapped.as_linetype().map(|steps| {
                    background.linetype = Some(Arc::from(steps));
                }),
                TableCellAesthetic::CornerRadius => mapped.as_number().map(|pt| {
                    background.corner_radius = Some(Length::Abs(pt));
                }),
                TableCellAesthetic::Color => mapped.as_color().map(|c| {
                    text.color = Some(ThemeColor::Fixed(c));
                }),
                TableCellAesthetic::TextSize => mapped.as_number().map(|pt| {
                    text.size_pt = Some(Length::Abs(pt));
                }),
                TableCellAesthetic::TextOutlineColor => mapped.as_color().map(|c| {
                    text.text_stroke = Some(ThemeColor::Fixed(c));
                }),
                TableCellAesthetic::TextOutlineWidth => mapped.as_number().map(|pt| {
                    text.text_linewidth_pt = Some(Length::Abs(pt));
                }),
                TableCellAesthetic::FontFamily => mapped.as_str().map(|s| {
                    text.font.family = Some(parse_font_family(s));
                }),
                // A NaN weight has no nearest valid one, so it applies
                // nothing and the cell keeps its inherited weight.
                TableCellAesthetic::FontWeight => {
                    mapped.as_number().filter(|n| !n.is_nan()).map(|n| {
                        text.font.weight = Some(FontWeight(n.clamp(1.0, 1000.0) as u16));
                    })
                }
                TableCellAesthetic::FontWidth => {
                    mapped.as_str().and_then(parse_font_width).map(|w| {
                        text.font.width = Some(w);
                    })
                }
                TableCellAesthetic::FontStyle => {
                    mapped.as_str().and_then(parse_font_style).map(|s| {
                        text.font.style = Some(s);
                    })
                }
                TableCellAesthetic::LineHeight => mapped.as_number().map(|m| {
                    text.lineheight = Some(Length::Rel(m));
                }),
                TableCellAesthetic::Tracking => mapped.as_number().map(|m| {
                    text.tracking = Some(Length::Rel(m));
                }),
                TableCellAesthetic::Underline => mapped.as_bool().map(|b| {
                    text.underline = Some(b);
                }),
                TableCellAesthetic::Strikethrough => mapped.as_bool().map(|b| {
                    text.strikethrough = Some(b);
                }),
                TableCellAesthetic::Align => mapped.as_str().and_then(parse_halign).map(|a| {
                    text.align = Some(a);
                }),
                TableCellAesthetic::Valign => mapped.as_str().and_then(parse_valign).map(|v| {
                    text.valign = Some(v);
                }),
            };
            any |= applied.is_some();
        }
        if !any {
            return None;
        }
        Some(TableCellTheme {
            text: Element::Set(text),
            background: Element::Set(background),
            padding: None,
        })
    }

    /// The kind the cell resolves its theme layer with. `resolved_cell`
    /// accepts no parity, only an ordinal — and reads the ordinal for
    /// nothing but parity selection — so a row override is expressed
    /// as an ordinal of the requested parity. Everything else reads
    /// `self.kind`, pick identity included, so the swap is invisible
    /// outside the striping layer. Only body and stub kinds stripe.
    fn styling_kind(&self, row_parity: Option<Parity>) -> TableCellKind {
        let Some(parity) = row_parity else {
            return self.kind;
        };
        let pin = |row: usize| {
            if Parity::of_ordinal(row) == parity {
                row
            } else {
                row ^ 1
            }
        };
        match self.kind {
            TableCellKind::Body { row } => TableCellKind::Body { row: pin(row) },
            TableCellKind::Stub { row } => TableCellKind::Stub { row: pin(row) },
            _ => self.kind,
        }
    }

    /// Resolve the cell's theme style and shape its text. This is the
    /// single point where a cell meets the theme; measure and draw
    /// both go through it, so a cell can't reserve a box styled one
    /// way and paint one styled another.
    ///
    /// `body_col` is the cell's column ordinal among the non-stub
    /// columns, which drives column-striping parity. `row_parity` is
    /// the row's striping override, if the consumer pinned one.
    /// `editable` shapes markdown text for an in-place editor (see
    /// [`CellText::shape`]).
    #[allow(clippy::too_many_arguments)]
    fn shape(
        &self,
        theme: &Theme,
        registry: &crate::plot::scale::ScaleRegistry,
        root_pt: f64,
        dpi: f64,
        images: &Arc<crate::image_registry::ImageRegistry>,
        body_col: usize,
        row_parity: Option<Parity>,
        editable: bool,
    ) -> StyledCell {
        let pt_to_px = dpi / 72.0;
        let table_theme = &theme.table;
        let resolved = table_theme.resolved_cell(self.styling_kind(row_parity), body_col, theme);
        // The cell's own aesthetics sit above the structural cascade,
        // fixed and scaled bindings in one layer.
        let aesthetics = self.aesthetics_override(registry);
        // An `Align` binding beats the cell's `align` field, which in
        // turn beats the theme: the field is the cell's base
        // alignment, and a binding is the later word on it.
        let bound_align = aesthetics.as_ref().and_then(|o| match &o.text {
            Element::Set(t) => t.align,
            _ => None,
        });
        let ResolvedTableCells {
            text: text_el,
            background,
            padding,
        } = match &aesthetics {
            Some(o) => resolved.with_override(o),
            None => resolved,
        };
        let margin = padding
            .map(|p| p.collapse(table_theme.cell_padding))
            .unwrap_or(table_theme.cell_padding);
        let (t, r, b, l) = margin.resolve(
            root_pt,
            crate::plot::theme::LengthAnchors::from_theme(theme),
        );
        let padding_px = (t * pt_to_px, r * pt_to_px, b * pt_to_px, l * pt_to_px);
        let Some(el) = text_el else {
            return StyledCell {
                kind: self.kind,
                row: self.row,
                col: self.col,
                text: None,
                background,
                align: HAlign::Start,
                valign: VAlign::Middle,
                angle: 0.0,
                color: crate::color::Color::TRANSPARENT,
                outline: None,
                filter: None,
                padding_px,
            };
        };
        let align = bound_align
            .or(self.align)
            .or(el.align)
            .expect("text_concrete_defaults sets align");
        let valign = el.valign.expect("text_concrete_defaults sets valign");
        // `Along` / `Across` follow a surface baseline; a cell has
        // none, so they resolve flat here as they do in
        // `draw_text_element_in_rect`.
        let angle = match el.angle.or(text_concrete_defaults().angle) {
            Some(Rotation::Degrees(d)) => (d as f64).to_radians(),
            _ => 0.0,
        };
        let anchors = crate::plot::theme::LengthAnchors::from_theme(theme);
        let style = text_style_from(&el, root_pt, anchors);
        // The fill the draw pass paints under this cell, cascaded the
        // same way — the backdrop a `Contrast` text color or outline
        // measures itself against. A cell without a fill measures
        // against the palette's `paper`, whatever actually sits behind
        // it.
        let fill_color = background.as_ref().and_then(|bg| {
            bg.cascade(&rect_concrete_defaults())
                .fill
                .map(|f| f.resolve(&theme.palette))
        });
        let color_tc = el
            .color
            .clone()
            .or_else(|| text_concrete_defaults().color.clone())
            .expect("text_concrete_defaults sets color");
        let color = match fill_color {
            Some(bg) => color_tc.resolve_against(&theme.palette, bg),
            None => color_tc.resolve(&theme.palette),
        };
        let outline = match fill_color {
            Some(bg) => text_outline_from_against(&el, &theme.palette, bg, dpi, anchors),
            None => text_outline_from(&el, &theme.palette, dpi, anchors),
        };
        let rich = match fill_color {
            Some(bg) => rich_chrome_for_against(&el, theme, bg, dpi, images),
            None => rich_chrome_for(&el, theme, dpi, images),
        };
        StyledCell {
            kind: self.kind,
            row: self.row,
            col: self.col,
            text: Some(std::rc::Rc::new(CellText::shape(
                &self.text,
                &style,
                dpi,
                rich.as_ref(),
                editable,
            ))),
            background,
            align,
            valign,
            angle,
            color,
            outline,
            filter: crate::plot::chrome::ElementFilterCtx::new(el.filter.as_ref(), theme, dpi),
            padding_px,
        }
    }
}

/// A cell with its style resolved and its text shaped — what both the
/// grid measure and the draw pass consume.
struct StyledCell {
    kind: TableCellKind,
    /// The grid row the cell's top edge sits in.
    row: u16,
    /// The grid column the cell's left edge sits in.
    col: u16,
    /// `None` when the cascade hid the cell's text — the background
    /// and padding still occupy their space.
    text: Option<std::rc::Rc<CellText>>,
    background: Option<crate::plot::theme::RectElement>,
    align: HAlign,
    valign: VAlign,
    /// The text element's rotation in radians; `0.0` draws flat.
    angle: f64,
    color: crate::color::Color,
    outline: Option<crate::plot::chrome::text::TextOutline>,
    /// The text element's filter, with its draw context.
    filter: Option<crate::plot::chrome::ElementFilterCtx>,
    /// Cell padding in pixels, `(top, right, bottom, left)` — raw,
    /// before the descender rebalance [`adjusted_v_padding`] applies
    /// at measure and draw time.
    padding_px: (f64, f64, f64, f64),
}

/// A cell's shaped text. The plain variant owns its run and re-breaks
/// it in place; the rich variant holds the natural-width cache entry —
/// never mutated, so other holders of the same key are unaffected —
/// plus the inputs that re-key the cache at a wrap width.
// The plain variant is the wider one, as on `ChromeRun`; boxing it
// would put an allocation on every plain cell a table shapes.
#[allow(clippy::large_enum_variant)]
enum CellText {
    /// Plain shaping, owned and uncached.
    Plain(crate::text::TextRun),
    /// Marquee-flavoured markdown, memoized through the chrome cache.
    Rich {
        /// The `Natural`-keyed cache entry: natural metrics and the
        /// unwrapped draw.
        natural: std::rc::Rc<crate::text::rich::RichTextRun>,
        /// The markdown source, re-keyed with the wrap width.
        source: String,
        /// The base style, part of the cache key.
        style: crate::text::TextStyle,
        /// The slot's markdown context, part of the cache key.
        chrome: RichChrome,
        /// Shaping dpi, part of the cache key.
        dpi: f64,
        /// Shaped for an in-place editor: the runs bypass the chrome
        /// cache, so the wrapped breaks this cell asked for are kept
        /// here instead — measure and draw ask for the same widths.
        editable: Option<std::cell::RefCell<Vec<EditableBreak>>>,
    },
}

/// One wrapped break of an editing cell's run: the wrap width's bits,
/// the alignment, and the run broken there.
type EditableBreak = (u32, HAlign, std::rc::Rc<crate::text::rich::RichTextRun>);

impl CellText {
    /// Shape `text` at its natural width, through whichever pipeline
    /// `rich` selects. `editable` shapes a rich cell for an in-place
    /// editor, keeping the empty paragraphs of trailing blank lines.
    fn shape(
        text: &str,
        style: &crate::text::TextStyle,
        dpi: f64,
        rich: Option<&RichChrome>,
        editable: bool,
    ) -> Self {
        let Some(rc) = rich else {
            let run = crate::text::TextRun::new(text, style, dpi);
            let _ = run.set_max_width(f32::INFINITY, HAlign::Start);
            return CellText::Plain(run);
        };
        let natural = chrome_rich_run(
            text,
            style,
            rc,
            dpi,
            crate::text::rich::RichTextWidth::Natural,
            HAlign::Start,
            editable,
        );
        CellText::Rich {
            natural,
            source: text.to_string(),
            style: style.clone(),
            chrome: rc.clone(),
            dpi,
            editable: editable.then(Default::default),
        }
    }

    /// Natural unwrapped width in pixels.
    fn natural_width(&self) -> f64 {
        match self {
            CellText::Plain(run) => run.natural_width(),
            CellText::Rich { natural, .. } => natural.natural_width(),
        }
    }

    /// Full line-box height at the natural width, half-leading
    /// included.
    fn natural_height(&self) -> f64 {
        match self {
            CellText::Plain(run) => run.natural_height(),
            CellText::Rich { natural, .. } => natural.natural_height(),
        }
    }

    /// Min-content width — the longest unbreakable cluster, the lower
    /// bound any wrap width is floored at.
    fn min_width(&self) -> f64 {
        match self {
            CellText::Plain(run) => run.min_width(),
            CellText::Rich { natural, .. } => natural.min_width(),
        }
    }

    /// Whether a content box `content_w` pixels wide is too narrow
    /// for the natural single line, so the text wraps. The one
    /// predicate measure and draw share: a cell can't reserve the
    /// height of one layout and paint the other. The tolerance keeps
    /// a column solved to exactly the natural width from wrapping on
    /// float noise.
    fn wraps_at(&self, content_w: f64) -> bool {
        content_w < self.natural_width() - 1e-6
    }

    /// Font descender of the natural layout's last line, in pixels.
    fn natural_last_line_descender(&self) -> f64 {
        match self {
            CellText::Plain(run) => {
                Self::unwrap_plain(run);
                run.last_line_descender()
            }
            CellText::Rich { natural, .. } => natural.last_line_descender(),
        }
    }

    /// The natural-width run, for the unwrapped draw.
    fn natural_ref(&self) -> CellTextRef<'_> {
        match self {
            CellText::Plain(run) => {
                Self::unwrap_plain(run);
                CellTextRef::Plain(run)
            }
            CellText::Rich { natural, .. } => CellTextRef::Rich(natural.clone()),
        }
    }

    /// Break a plain run back to its natural single line. The run
    /// re-breaks in place for a wrap, so whatever width was asked
    /// last is still applied; the natural readers restore it rather
    /// than depend on the order measure and draw ran in. Free when
    /// the run already holds the natural break.
    fn unwrap_plain(run: &crate::text::TextRun) {
        let _ = run.set_max_width(f32::INFINITY, HAlign::Start);
    }

    /// The run broken at `tw` pixels with `align`: the plain run
    /// re-broken in place, or the rich cache entry keyed at that
    /// width. `tw` floors at the min-content width.
    fn wrapped_run(&self, tw: f64, align: HAlign) -> CellTextRef<'_> {
        let tw = tw.max(self.min_width());
        match self {
            CellText::Plain(run) => {
                run.set_max_width(tw as f32, align);
                CellTextRef::Plain(run)
            }
            CellText::Rich {
                source,
                style,
                chrome,
                dpi,
                editable,
                ..
            } => {
                let shape = || {
                    chrome_rich_run(
                        source,
                        style,
                        chrome,
                        *dpi,
                        crate::text::rich::RichTextWidth::Fixed(tw as f32),
                        align,
                        editable.is_some(),
                    )
                };
                let Some(breaks) = editable else {
                    return CellTextRef::Rich(shape());
                };
                let key = (tw as f32).to_bits();
                let mut breaks = breaks.borrow_mut();
                if let Some((.., run)) = breaks.iter().find(|(w, a, _)| *w == key && *a == align) {
                    return CellTextRef::Rich(run.clone());
                }
                let run = shape();
                breaks.push((key, align, run.clone()));
                CellTextRef::Rich(run)
            }
        }
    }
}

/// A run broken at a wrap width: borrowed for a plain cell (the run
/// re-broke in place), an owned cache handle for a rich one.
enum CellTextRef<'a> {
    /// A plain run, broken at the wrap width.
    Plain(&'a crate::text::TextRun),
    /// A rich cache entry keyed at the wrap width.
    Rich(std::rc::Rc<crate::text::rich::RichTextRun>),
}

impl CellTextRef<'_> {
    /// Line-box height at the current break, half-leading included.
    fn line_box_height(&self) -> f64 {
        match self {
            CellTextRef::Plain(run) => run.current_height(),
            CellTextRef::Rich(run) => run.current_height(),
        }
    }

    /// Font descender of the current layout's last line, in pixels.
    fn last_line_descender(&self) -> f64 {
        match self {
            CellTextRef::Plain(run) => run.last_line_descender(),
            CellTextRef::Rich(run) => run.last_line_descender(),
        }
    }

    /// Draw the run with its top-left at `(x, y)`. `outline` applies
    /// to the plain path only — a markdown cell carries its outline
    /// on the sheet's `base` selector.
    #[allow(clippy::too_many_arguments)]
    fn draw(
        &self,
        scene: &mut dyn SceneBuilder,
        x: f64,
        y: f64,
        brush: &crate::brush::Brush,
        outline: Option<&crate::plot::chrome::text::TextOutline>,
        transform: Affine,
        pick_id: PickId,
    ) {
        match self {
            CellTextRef::Plain(run) => {
                crate::plot::chrome::text::draw_text_outline_pass(
                    scene, outline, run, x, y, transform,
                );
                crate::text::draw_text(scene, run, x, y, brush, transform, pick_id);
            }
            CellTextRef::Rich(run) => {
                crate::text::rich::draw_rich_text(
                    scene,
                    run,
                    x,
                    y,
                    crate::text::rich::RichAnchor {
                        h: crate::text::rich::HAnchor::Left,
                        v: crate::text::rich::VAnchor::Top,
                    },
                    transform,
                    pick_id,
                );
            }
        }
    }
}

/// The `geom_label` padding rebalance, computed against the last
/// line's descender of whatever layout the cell is about to report or
/// draw — natural or wrapped. The top padding bumps up to at least
/// the descender and the bottom shrinks by the same amount, so the
/// descender allocation below the baseline moves above the ascender
/// and the visible glyphs sit centred in the cell whether or not the
/// text descends ("men" balances like "jay"), at the cost of a
/// shallower true descender's clearance to the cell edge. Returns
/// `(top, bottom)`.
fn adjusted_v_padding(padding_px: (f64, f64, f64, f64), descender: f64) -> (f64, f64) {
    let (t, _, b, _) = padding_px;
    (t.max(descender), (b - descender).max(0.0))
}

/// The cells along one grid edge covering each elementary segment of
/// it in turn, in cell-index order — the order the edge walk considers
/// claims in, which decides ties. Segments must be visited in
/// ascending order. Every cell's extent ends are cut points of the
/// edge, so a cell covers a segment exactly when it covers the
/// segment's start.
struct CoverSweep {
    /// `(start, end, cell)`, sorted by start.
    pending: Vec<(f64, f64, usize)>,
    next: usize,
    /// `(cell, end)` for the cells covering the current segment,
    /// sorted by cell.
    active: Vec<(usize, f64)>,
    covering: Vec<usize>,
}

impl CoverSweep {
    /// A sweep over `cells`, each spanning `extent(cell)` along the edge.
    fn new(cells: &[usize], extent: &dyn Fn(usize) -> (f64, f64)) -> Self {
        let mut pending: Vec<(f64, f64, usize)> = cells
            .iter()
            .map(|&i| {
                let (lo, hi) = extent(i);
                (lo, hi, i)
            })
            .collect();
        pending.sort_by(|a, b| a.0.total_cmp(&b.0));
        Self {
            pending,
            next: 0,
            active: Vec::new(),
            covering: Vec::new(),
        }
    }

    /// The cells covering the segment starting at `at`.
    fn advance(&mut self, at: f64) -> &[usize] {
        while let Some(&(lo, hi, i)) = self.pending.get(self.next) {
            if lo > at {
                break;
            }
            let pos = self.active.partition_point(|&(j, _)| j < i);
            self.active.insert(pos, (i, hi));
            self.next += 1;
        }
        self.active.retain(|&(_, hi)| hi > at);
        self.covering.clear();
        self.covering.extend(self.active.iter().map(|&(i, _)| i));
        &self.covering
    }
}

/// The anchor block a cell kind draws with: title, subtitle, body,
/// caption — indexes into [`BlockAnchors::offsets`].
fn block_index(kind: TableCellKind) -> usize {
    match kind {
        TableCellKind::Title => 0,
        TableCellKind::Subtitle => 1,
        TableCellKind::Caption => 3,
        _ => 2,
    }
}

/// The translation each block of the solved table draws with, plus
/// the solved-space block boundaries the rule pass maps segments
/// against. Without [`Table::anatomy_chrome`] every block shares one
/// offset and the boundaries never bind — the single-anchor case.
struct BlockAnchors {
    /// Per-block translation: title, subtitle, body, caption.
    offsets: [crate::geometry::Vec2; 4],
    /// Solved y at or below which a segment anchors to the title block.
    title_bottom: f64,
    /// Solved y at or below which a segment anchors to the subtitle block.
    subtitle_bottom: f64,
    /// Solved y at or above which a segment anchors to the caption block.
    caption_top: f64,
}

impl BlockAnchors {
    /// One offset for every block; the boundaries send every segment
    /// to the body block, which carries the same offset anyway.
    fn uniform(offset: crate::geometry::Vec2) -> Self {
        Self {
            offsets: [offset; 4],
            title_bottom: f64::NEG_INFINITY,
            subtitle_bottom: f64::NEG_INFINITY,
            caption_top: f64::INFINITY,
        }
    }

    /// The offset for a horizontal segment at solved `y`. A segment
    /// on a block boundary anchors to the block above it, closing
    /// that block's box.
    fn h_offset(&self, y: f64) -> crate::geometry::Vec2 {
        let i = if y <= self.title_bottom {
            0
        } else if y <= self.subtitle_bottom {
            1
        } else if y >= self.caption_top {
            3
        } else {
            2
        };
        self.offsets[i]
    }

    /// A vertical segment split at the block boundaries: each piece
    /// `(y0, y1)` with the offset of the block it falls in.
    fn v_pieces(&self, y0: f64, y1: f64) -> Vec<(f64, f64, crate::geometry::Vec2)> {
        [
            (f64::NEG_INFINITY, self.title_bottom, 0usize),
            (self.title_bottom, self.subtitle_bottom, 1),
            (self.subtitle_bottom, self.caption_top, 2),
            (self.caption_top, f64::INFINITY, 3),
        ]
        .into_iter()
        .filter_map(|(lo, hi, i)| {
            let (py0, py1) = (y0.max(lo), y1.min(hi));
            (py1 > py0).then_some((py0, py1, self.offsets[i]))
        })
        .collect()
    }
}

/// Each grid column's ordinal among the non-stub columns: column
/// striping counts from the first body column, the way row striping
/// counts from the first body row, so stub columns neither stripe nor
/// shift the parity of the columns after them. A column is a stub
/// column when a stub, stub-head or stub row-group cell covers it.
fn body_column_ordinals(cells: &[TableCell], n_cols: usize) -> Vec<usize> {
    let mut is_stub = vec![false; n_cols];
    for c in cells.iter().filter(|c| {
        matches!(
            c.kind,
            TableCellKind::Stub { .. } | TableCellKind::StubHead | TableCellKind::StubRowGroup
        )
    }) {
        let (lo, hi) = (c.col as usize, c.col as usize + c.col_span as usize);
        for stub in is_stub.iter_mut().take(hi.min(n_cols)).skip(lo) {
            *stub = true;
        }
    }
    let mut next = 0;
    is_stub
        .iter()
        .map(|&stub| {
            let ordinal = next;
            next += usize::from(!stub);
            ordinal
        })
        .collect()
}

/// A fixed-size leaf — the table's inner grid only ever solves
/// content-sized tracks, so the measure is a constant.
struct CellMeasure {
    text: Option<std::rc::Rc<CellText>>,
    /// Raw cell padding in pixels, `(top, right, bottom, left)`.
    padding_px: (f64, f64, f64, f64),
    align: HAlign,
    /// Text rotation in radians; `0.0` lays out flat.
    angle: f64,
}

/// A cell's leaf measure: content-sized on both axes, with the height
/// re-breaking the text when the solved width comes out narrower than
/// the natural width. The width hint stays the natural width, so
/// `Auto` columns size to content and never wrap; wrapping is what a
/// pinned column (extent, percent, or `fr`) narrower than the content
/// gets.
impl Measure for CellMeasure {
    fn width_hint(&self, _dpi: f64) -> WidthHint {
        let (_, r, _, l) = self.padding_px;
        let Some(text) = &self.text else {
            return WidthHint::Min(l + r);
        };
        // A rotated cell reserves the rotated bounding box of its
        // natural run.
        let w = if self.angle.abs() > 1e-9 {
            rotated_wrap_width(text.natural_width(), text.natural_height(), self.angle)
        } else {
            text.natural_width()
        };
        WidthHint::Min(w + l + r)
    }

    fn height_at(&self, width: f64, _dpi: f64) -> f64 {
        let (pt, pr, pb, pl) = self.padding_px;
        let Some(text) = &self.text else {
            return pt + pb;
        };
        if self.angle.abs() > 1e-9 {
            // A rotated cell draws its natural-width run — it never
            // wraps — and reserves the rotated bounding box plus the
            // raw padding: the descender rebalance is a baseline
            // adjustment and does not translate across a rotation.
            return rotated_wrap_width(text.natural_height(), text.natural_width(), self.angle)
                + pt
                + pb;
        }
        let content_w = width - pl - pr;
        if !text.wraps_at(content_w) {
            let (t, b) = adjusted_v_padding(self.padding_px, text.natural_last_line_descender());
            text.natural_height() + t + b
        } else {
            let wrapped = text.wrapped_run(content_w, self.align);
            let (t, b) = adjusted_v_padding(self.padding_px, wrapped.last_line_descender());
            wrapped.line_box_height() + t + b
        }
    }
}

/// The built inner grid plus its shaped cells, before solving. Shared
/// between the panel measure (which only needs sizes) and the draw
/// pass (which needs the runs and styles too).
///
/// The grid is immutable once built, so its natural size and its
/// solved layouts are pure functions of `dpi` and width; the memos
/// below let the measures sharing one grid — and the solver's repeated
/// queries of each — pay for a solve once per distinct width.
struct InnerGrid {
    grid: Grid,
    entries: Vec<(CellId, StyledCell)>,
    /// `natural_size` at the dpi (in bits) it was last asked for.
    natural: std::cell::Cell<Option<(u64, (f64, f64))>>,
    /// The most recent solves, keyed by `(width, dpi)` in bits.
    layouts: std::cell::RefCell<Vec<LayoutMemoEntry>>,
}

/// One memoized solve: `(width, dpi)` in bits, and the layout.
type LayoutMemoEntry = ((u64, u64), std::rc::Rc<crate::layout::Layout>);

/// How many solved layouts an [`InnerGrid`] keeps. The anatomy bands
/// and the body each query at their own width, and the outer solver
/// revisits each a few times.
const INNER_LAYOUT_MEMO: usize = 8;

impl InnerGrid {
    /// Solve at `width` pixels and collect every cell's rect, plus the
    /// rule positions derived from the solved geometry.
    fn solve_at(self, width: f64, dpi: f64) -> SolvedTable {
        let layout = self.grid.solve(Size::new(width.max(1.0), 1.0e7), dpi);
        let mut cells = Vec::with_capacity(self.entries.len());
        for (id, styled) in self.entries {
            let Some(rect) = layout.rect(id) else {
                continue;
            };
            cells.push(SolvedCell {
                kind: styled.kind,
                row: styled.row,
                col: styled.col,
                rect,
                text: styled.text,
                background: styled.background,
                align: styled.align,
                valign: styled.valign,
                angle: styled.angle,
                color: styled.color,
                outline: styled.outline,
                filter: styled.filter,
                padding_px: styled.padding_px,
            });
        }
        SolvedTable { cells }
    }

    /// The table's intrinsic minimum size: content-sized tracks at
    /// their content size, a percent-width column floored at the
    /// absolute part of its extent — it resolves against the panel
    /// being measured, which is what the caller is asking for.
    fn natural_size(&self, dpi: f64) -> (f64, f64) {
        if let Some((key, size)) = self.natural.get() {
            if key == dpi.to_bits() {
                return size;
            }
        }
        let size = self.grid.natural_size(dpi);
        let size = (size.width, size.height);
        self.natural.set(Some((dpi.to_bits(), size)));
        size
    }

    /// The grid solved at `width` pixels, memoized per width.
    fn layout_at(&self, width: f64, dpi: f64) -> std::rc::Rc<crate::layout::Layout> {
        let width = width.max(1.0);
        let key = (width.to_bits(), dpi.to_bits());
        let mut layouts = self.layouts.borrow_mut();
        if let Some(pos) = layouts.iter().position(|(k, _)| *k == key) {
            // Most recently used last, so eviction drops the oldest.
            let hit = layouts.remove(pos);
            let layout = std::rc::Rc::clone(&hit.1);
            layouts.push(hit);
            return layout;
        }
        let layout = std::rc::Rc::new(self.grid.solve(Size::new(width, 1.0e7), dpi));
        if layouts.len() >= INNER_LAYOUT_MEMO {
            layouts.remove(0);
        }
        layouts.push((key, std::rc::Rc::clone(&layout)));
        layout
    }

    /// The solved height of the cells matching `keep` at `width` — the
    /// union of their rects. Zero when no cell matches.
    fn block_height_at(&self, width: f64, dpi: f64, keep: impl Fn(TableCellKind) -> bool) -> f64 {
        let layout = self.layout_at(width, dpi);
        let mut bbox: Option<Rect> = None;
        for (id, styled) in &self.entries {
            if !keep(styled.kind) {
                continue;
            }
            if let Some(r) = layout.rect(*id) {
                bbox = Some(match bbox {
                    Some(b) => b.union(r),
                    None => r,
                });
            }
        }
        bbox.map(|b| b.height()).unwrap_or(0.0)
    }
}

/// A solved cell: its rect in the inner grid's coordinate space, its
/// shaped run, and everything the draw pass needs.
struct SolvedCell {
    rect: Rect,
    /// The grid row the cell's top edge sits in.
    row: u16,
    /// The grid column the cell's left edge sits in.
    col: u16,
    text: Option<std::rc::Rc<CellText>>,
    background: Option<crate::plot::theme::RectElement>,
    align: HAlign,
    valign: VAlign,
    /// The text element's rotation in radians; `0.0` draws flat.
    angle: f64,
    color: crate::color::Color,
    outline: Option<crate::plot::chrome::text::TextOutline>,
    filter: Option<crate::plot::chrome::ElementFilterCtx>,
    padding_px: (f64, f64, f64, f64),
    kind: TableCellKind,
}

/// The solved table: cell rects in the inner grid's coordinate space.
/// Rule geometry is derived from the cells at draw time, edge by edge.
struct SolvedTable {
    cells: Vec<SolvedCell>,
}

impl SolvedTable {
    /// The bounding box of every cell — the table's drawn extent.
    fn bounding_box(&self) -> Option<Rect> {
        self.cells.iter().map(|c| c.rect).reduce(|a, b| a.union(b))
    }
}

/// The rect a cell's background fill and border claims sit on: the
/// track rect for every kind but a spanner, which `half_gap` insets
/// horizontally so two adjacent spanners' fills and rules never
/// touch. Cell text keeps the full track rect. A gap wider than the
/// span collapses the rect onto its center rather than inverting it.
fn claim_rect(cell: &SolvedCell, half_gap: f64) -> Rect {
    if half_gap > 0.0 && matches!(cell.kind, TableCellKind::Spanner) {
        let r = cell.rect;
        let cx = (r.x0 + r.x1) / 2.0;
        Rect::new(
            (r.x0 + half_gap).min(cx),
            r.y0,
            (r.x1 - half_gap).max(cx),
            r.y1,
        )
    } else {
        cell.rect
    }
}

/// The panel-slot measure: reports the table's natural size so `Auto`
/// composition tracks size to it. With [`Table::anatomy_chrome`] on it
/// reports the body block only — the heading and caption are measured
/// by their own band reservations — and the cell spans the rows
/// between the Subtitle and Caption bands.
struct TableMeasure {
    inner: std::rc::Rc<InnerGrid>,
    anatomy: bool,
}

impl Measure for TableMeasure {
    fn width_hint(&self, dpi: f64) -> WidthHint {
        WidthHint::Min(self.inner.natural_size(dpi).0)
    }

    fn height_at(&self, width: f64, dpi: f64) -> f64 {
        self.inner.block_height_at(width, dpi, |kind| {
            !self.anatomy || !is_anatomy_chrome_kind(kind)
        })
    }
}

/// Whether the kind lives in an anatomy band rather than the body when
/// [`Table::anatomy_chrome`] is on.
fn is_anatomy_chrome_kind(kind: TableCellKind) -> bool {
    matches!(
        kind,
        TableCellKind::Title | TableCellKind::Subtitle | TableCellKind::Caption
    )
}

/// Which anatomy band a [`ChromeMeasure`] reports.
enum ChromeBand {
    Title,
    Subtitle,
    Caption,
}

impl ChromeBand {
    /// Whether a cell kind belongs to this band.
    fn matches(&self, kind: TableCellKind) -> bool {
        match self {
            ChromeBand::Title => matches!(kind, TableCellKind::Title),
            ChromeBand::Subtitle => matches!(kind, TableCellKind::Subtitle),
            ChromeBand::Caption => matches!(kind, TableCellKind::Caption),
        }
    }
}

/// A band reservation for [`Table::anatomy_chrome`]: no width of its
/// own (the band belongs to the anatomy, not the table), and the
/// height of the table's chrome block for that band at the queried
/// width — zero when the table has no such cells, which still
/// registers the band rect and picks up a neighbor's size.
struct ChromeMeasure {
    inner: std::rc::Rc<InnerGrid>,
    band: ChromeBand,
}

impl Measure for ChromeMeasure {
    fn width_hint(&self, _dpi: f64) -> WidthHint {
        WidthHint::Min(0.0)
    }

    fn height_at(&self, width: f64, dpi: f64) -> f64 {
        self.inner
            .block_height_at(width, dpi, |kind| self.band.matches(kind))
    }
}
