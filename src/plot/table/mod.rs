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
//! [`TableTheme`](crate::plot::theme::TableTheme), driven by cell
//! *kinds* — a column label is a `ColumnLabel` cell, not "whatever is
//! in row 0" — and the draw path reads only resolved theme values.
//!
//! Cell aesthetics are set per cell as [`CellAesthetic`] values —
//! **fixed** (`Raw`, an output-space value that bypasses scales, like a
//! geom's `Raw(...)` channel) or **scaled** (a value plus a scale name,
//! mapped through the composition's `ScaleRegistry` exactly as a geom
//! channel is). The value is typically the cell's own, but any cell can
//! carry any value, so one cell can style an entire row's cells. Cell
//! aesthetics sit above the structural theme; both kinds travel in plot
//! documents.
//!
//! Columns and rows can additionally be *blessed* with structural
//! metadata ([`TableColumn::role`], [`TableRow::role`]). This is inert
//! at render time — styling stays kind-driven — and exists so the
//! producer's structural claims travel with the table (documents
//! included) for consumers that introspect structure, and for future
//! behavior like sticky rows in scrolling tables.
//!
//! Internally a table is one measured cell in the patch's
//! [`Slot::Panel`]. Its own geometry is solved by a private inner
//! [`crate::layout::Grid`] with `Auto` / `Fixed` tracks, the same
//! technique the legend's discrete stack uses. With `Auto` composition
//! tracks the table sizes itself to its content; with `Fr` tracks it
//! keeps its natural size and stays anchored to the panel's top-left.

use std::sync::Arc;

use crate::composition::{Composition, Patch, Slot};
use crate::geometry::{Affine, Rect, Shape as _, Size};
use crate::layout::{Cell, CellId, Extent, Grid, Measure, Placement, Track, WidthHint};
use crate::path::FillRule;
use crate::pick::PickId;
use crate::plot::chrome::root_text_pt;
use crate::plot::chrome::text::{rich_chrome_for, text_outline_from, text_style_from, ChromeRun};
use crate::plot::pick::{item_scope, part_scope, table_scope, PlotPart};
use crate::plot::plot::PlotError;
use crate::plot::theme::{
    rect_concrete_defaults, text_concrete_defaults, Element, FontFamily, FontStyle, FontWeight,
    FontWidth, FrameSide, HAlign, HeadingRole, InteriorOrientation, Length, RectElement,
    ResolvedTableCells, RulePosition, RuleRegion, TableCellTheme, TableTheme, TextElement, Theme,
    ThemeColor, ThemePart, VAlign,
};
use crate::scales::Value;
use crate::scene::SceneBuilder;
use crate::stroke::Stroke;

/// The structural blessing of one grid column. Structural metadata,
/// not styling: `role` is the producer's claim about the column's
/// place in the table's structure, carried (documents included) for
/// consumers that introspect structure and for future behavior like
/// sticky columns — the renderer's styling stays kind-driven and never
/// reads it. `width` is the one render-visible field, and it is
/// layout, not styling.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TableColumn {
    /// Column width. `None` sizes to content; `Some` pins the track —
    /// an [`Extent`] with a `percent` component resolves against the
    /// panel's width.
    pub width: Option<Extent>,
    /// The column's structural role. Inert at render time.
    pub role: TableColumnRole,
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

/// The structural blessing of one grid row. Inert metadata: nothing at
/// render time reads the role — styling stays kind-driven, and the
/// header rule derives from header-cell kinds. The claim travels with
/// the table so a consumer never has to infer row structure by
/// inspecting cells (sticky headers / footers in scrolling tables).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TableRow {
    /// The row's structural role.
    pub role: TableRowRole,
    /// The row's row-group membership. Rows sharing a tag form one
    /// group, and the `row_group` rule claims the boundaries where
    /// two different groups meet — a group against ungrouped rows
    /// (the heading above, an ungrouped stretch, the table's end)
    /// carries no row-group rule. `None` opts the row out of
    /// grouping. This is the one blessing a render reads; `role`
    /// stays inert.
    pub group: Option<u32>,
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
        })
    }

    /// Build a table from already-decoded parts, running the same
    /// grid validation as [`Table::validate`]. This is the document
    /// reader's reconstruction path; callers assembling a table by
    /// hand want the builder methods.
    #[cfg(feature = "document-read")]
    pub(crate) fn from_cells(
        composition: &Composition,
        patch_id: String,
        cells: Vec<TableCell>,
        columns: Vec<TableColumn>,
        rows: Vec<TableRow>,
        theme_override: Option<ThemePart>,
    ) -> Result<Self, PlotError> {
        let mut table = Self::try_new(composition, patch_id)?;
        table.cells = cells;
        table.columns = columns;
        table.rows = rows;
        table.theme_override = theme_override;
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

    /// Append a grid column's structural blessing. Columns are
    /// grid-indexed: the first `column` call describes grid column 0.
    pub fn column(mut self, column: TableColumn) -> Self {
        self.columns.push(column);
        self
    }

    /// Pin grid column `col`'s width, growing the blessing vec with
    /// defaults as needed. `None` sizes to content.
    pub fn column_width(mut self, col: usize, width: Extent) -> Self {
        self.columns
            .resize_with(self.columns.len().max(col + 1), TableColumn::default);
        self.columns[col].width = Some(width);
        self
    }

    /// Bless grid column `col` with a structural role — inert metadata
    /// carried for consumers, never a styling input.
    pub fn column_role(mut self, col: usize, role: TableColumnRole) -> Self {
        self.columns
            .resize_with(self.columns.len().max(col + 1), TableColumn::default);
        self.columns[col].role = role;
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
        self.rows
            .resize_with(self.rows.len().max(row + 1), TableRow::default);
        self.rows[row].role = role;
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
        self.rows
            .resize_with(self.rows.len().max(row + 1), TableRow::default);
        self.rows[row].group = Some(group);
        self
    }

    /// Install a sparse theme override merged over the composition's
    /// theme for this table only.
    pub fn theme_override(mut self, part: ThemePart) -> Self {
        self.theme_override = Some(part);
        self
    }

    // ── Accessors (the document codec reads through these) ───────────

    /// The positioned cells, in insertion order.
    pub fn cells_ref(&self) -> &[TableCell] {
        &self.cells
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

    /// The table's sparse theme override, if set.
    pub fn theme_override_ref(&self) -> Option<&ThemePart> {
        self.theme_override.as_ref()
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
        let measure = TableMeasure {
            inner: self.build_grid(theme, registry, dpi, images),
        };
        patch.slot(Slot::Panel, Cell::measured(measure))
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
        let dy = match table_theme.valign {
            VAlign::Top | VAlign::Baseline => 0.0,
            VAlign::Middle => (panel.height() - bbox.height()) / 2.0,
            VAlign::Bottom => panel.height() - bbox.height(),
        };
        let offset = crate::geometry::Vec2::new(panel.x0 - bbox.x0 + dx, panel.y0 - bbox.y0 + dy);
        let translate = |r: Rect| r + offset;
        let half_gap = table_theme.spanner_gap.resolve(root_text_pt(theme)) * dpi / 144.0;

        // Backgrounds first, under every rule and label. Each fill
        // overhangs its right and bottom edges by half a device pixel
        // (clamped to the table's bounds): two abutting fills at a
        // fractional edge would otherwise antialias into a faint
        // seam of the color behind them.
        let overhang = 0.5 * 96.0 / dpi;
        let bounds = translate(bbox);
        for cell in &solved.cells {
            let Some(bg) = &cell.background else {
                continue;
            };
            let claim = translate(claim_rect(cell, half_gap));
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
            let defaults = rect_concrete_defaults();
            let bg = bg.cascade(&defaults);
            let Some(fill) = &bg.fill else {
                continue;
            };
            let radius_pt = bg
                .corner_radius
                .or(defaults.corner_radius)
                .map(|l| l.resolve(0.0))
                .unwrap_or(0.0);
            let radius_px = (radius_pt * dpi / 72.0).max(0.0);
            let path: crate::path::Path = if radius_px > 0.0 {
                crate::primitives::rounded_rect(rect, radius_px)
            } else {
                rect.to_path(0.0)
            };
            scene.push_pick_scope(&part_scope(cell.kind.part()));
            scene.fill(
                FillRule::NonZero,
                Affine::IDENTITY,
                &crate::brush::Brush::Solid(fill.resolve(&theme.palette)),
                None,
                &path,
                PickId::Skip,
            );
            scene.pop_pick_scope();
        }

        // Rules between regions.
        self.draw_rules(scene, &solved, offset, table_theme, theme, dpi);

        // Cell text on top.
        for cell in &solved.cells {
            let Some(run) = &cell.run else {
                continue;
            };
            let rect = translate(cell.rect);
            let (pt, pr, pb, pl) = cell.padding_px;
            let content = Rect::new(
                rect.x0 + pl,
                rect.y0 + pt,
                (rect.x1 - pr).max(rect.x0 + pl),
                (rect.y1 - pb).max(rect.y0 + pt),
            );
            let line_h = run.line_box_height();
            let run_w = run.width();
            let x = match cell.align {
                // Justified text is a multi-line concept; table cells
                // draw one line, so it reads as start-aligned.
                HAlign::Start | HAlign::Justify => content.x0,
                HAlign::Center => content.x0 + (content.width() - run_w) / 2.0,
                HAlign::End => (content.x1 - run_w).max(content.x0),
            };
            // Baseline reads as top here, the same fallback the
            // rect-anchored chrome text path uses.
            let y = match cell.valign {
                VAlign::Top | VAlign::Baseline => content.y0,
                VAlign::Middle => content.y0 + (content.height() - line_h).max(0.0) / 2.0,
                VAlign::Bottom => (content.y1 - line_h).max(content.y0),
            };
            scene.push_pick_scope(&part_scope(cell.kind.part()));
            if let Some(item) = cell.kind.item() {
                scene.push_pick_scope(&item_scope(item));
            }
            run.draw(
                scene,
                x,
                y,
                &crate::brush::Brush::Solid(cell.color),
                cell.outline.as_ref(),
                Affine::IDENTITY,
                PickId::Skip,
            );
            if cell.kind.item().is_some() {
                scene.pop_pick_scope();
            }
            scene.pop_pick_scope();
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
    /// requires.
    fn draw_rules(
        &self,
        scene: &mut dyn SceneBuilder,
        solved: &SolvedTable,
        offset: crate::geometry::Vec2,
        table_theme: &TableTheme,
        theme: &Theme,
        dpi: f64,
    ) {
        if solved.bounding_box().is_none() {
            return;
        }
        let pt_to_px = dpi / 72.0;
        let half_gap = table_theme.spanner_gap.resolve(root_text_pt(theme)) * pt_to_px / 2.0;
        // The rect a cell's border claims sit on. Region boxes and
        // bounding extents keep the full track rects: a spanner's gap
        // trims its own claims, never the blocks' inference extents
        // or the row-group separator's reach.
        let claim_rects: Vec<Rect> = solved
            .cells
            .iter()
            .map(|c| claim_rect(c, half_gap))
            .collect();

        let draw_rule = |scene: &mut dyn SceneBuilder,
                         position: RulePosition,
                         from: crate::geometry::Point,
                         to: crate::geometry::Point| {
            let Some(rule) = table_theme.resolved_rule(position, theme) else {
                return;
            };
            let width_px = rule
                .linewidth_pt
                .resolve(crate::plot::theme::DEFAULT_LINEWIDTH_PT)
                * pt_to_px;
            if width_px <= 0.0 {
                return;
            }
            // Butt caps and miter joins, matching cell borders: square
            // ends that don't poke past the edge.
            let stroke = Stroke::new(width_px)
                .with_caps(crate::stroke::Cap::Butt)
                .with_join(crate::stroke::Join::Miter);
            let color = rule.color;
            let brush = crate::brush::Brush::Solid(color.resolve(&theme.palette));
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
            for &(sub_w, off) in line_style
                .substrokes(width_px)
                .iter()
                .take(line_style.count())
            {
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
        // Tie-break ranks: lower wins at equal width.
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
        // Tie ranks for the regions — the gt attribution: the
        // subtitle → labels edge belongs to the labels block, the
        // stub | body edge to the stub, and the summary | grand
        // summary edge to the grand summary that marks it.
        let rank = |region: RuleRegion| -> u8 {
            match region {
                RuleRegion::Labels => 3,
                RuleRegion::Header => 4,
                RuleRegion::Stub => 5,
                RuleRegion::Body => 6,
                RuleRegion::GrandSummary => 7,
                RuleRegion::Summary => 8,
                RuleRegion::Footer => 9,
                RuleRegion::All => 10,
            }
        };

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
                w.map(|l| l.resolve(crate::plot::theme::DEFAULT_LINEWIDTH_PT) * pt_to_px)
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

        let rule_width = |pos: RulePosition| -> f64 {
            table_theme.resolved_rule(pos, theme).map_or(0.0, |rule| {
                rule.linewidth_pt
                    .resolve(crate::plot::theme::DEFAULT_LINEWIDTH_PT)
                    * pt_to_px
            })
        };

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

        // Horizontal edges: every y where a cell starts or ends.
        let mut ys: Vec<f64> = solved
            .cells
            .iter()
            .flat_map(|c| [c.rect.y0, c.rect.y1])
            .collect();
        ys.sort_by(f64::total_cmp);
        ys.dedup();
        for &y in &ys {
            let above: Vec<usize> = solved
                .cells
                .iter()
                .enumerate()
                .filter_map(|(i, c)| (c.rect.y1 == y).then_some(i))
                .collect();
            let below: Vec<usize> = solved
                .cells
                .iter()
                .enumerate()
                .filter_map(|(i, c)| (c.rect.y0 == y).then_some(i))
                .collect();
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
            cuts.sort_by(f64::total_cmp);
            cuts.dedup();
            for w in cuts.windows(2) {
                let (x0, x1) = (w[0], w[1]);
                let cover = |i: usize| {
                    let (cx0, cx1) = claim_x(i);
                    cx0 <= x0 && cx1 >= x1
                };
                // The region a segment side belongs to: the most
                // specific region among the covering cells, or the
                // inferred region for a void inside a block's band.
                let band_of = |cells: &[usize], infer: Option<RuleRegion>| {
                    cells
                        .iter()
                        .copied()
                        .filter(|&i| cover(i))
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
                    &above,
                    infer_h(&labels_box, RuleRegion::Labels, true)
                        .or_else(|| infer_h(&body_box, RuleRegion::Body, true)),
                );
                let below_region = band_of(
                    &below,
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
                let in_cell_interior = solved
                    .cells
                    .iter()
                    .any(|c| c.rect.x0 <= x0 && c.rect.x1 >= x1 && c.rect.y0 < y && y < c.rect.y1);
                const ROW_GROUP_RULE: u8 = 3;
                if row_group_boundary
                    && !in_cell_interior
                    && gridded_box.is_some_and(|g| x0 >= g.x0 && x1 <= g.x1)
                {
                    consider!(
                        rule_width(RulePosition::RowGroup),
                        ROW_GROUP_RULE,
                        EdgeStyle::Rule(RulePosition::RowGroup),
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
                        for (region, side) in [
                            a.map(|r| (r, FrameSide::Bottom)),
                            b.map(|r| (r, FrameSide::Top)),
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
                for &i in above.iter().filter(|&&i| cover(i)) {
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
                for &i in below.iter().filter(|&&i| cover(i)) {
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
        let mut xs: Vec<f64> = track_rects.iter().flat_map(|r| [r.x0, r.x1]).collect();
        xs.sort_by(f64::total_cmp);
        xs.dedup();
        for &x in &xs {
            let left: Vec<usize> = track_rects
                .iter()
                .enumerate()
                .filter_map(|(i, r)| (r.x1 == x).then_some(i))
                .collect();
            let right: Vec<usize> = track_rects
                .iter()
                .enumerate()
                .filter_map(|(i, r)| (r.x0 == x).then_some(i))
                .collect();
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
            for w in cuts.windows(2) {
                let (y0, y1) = (w[0], w[1]);
                let cover = |i: usize| {
                    let r = &track_rects[i];
                    r.y0 <= y0 && r.y1 >= y1
                };
                let band_of = |cells: &[usize], infer: Option<RuleRegion>| {
                    cells
                        .iter()
                        .copied()
                        .filter(|&i| cover(i))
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
                    &left,
                    infer_v(&labels_box, RuleRegion::Labels, true)
                        .or_else(|| infer_v(&body_box, RuleRegion::Body, true)),
                );
                let right_region = band_of(
                    &right,
                    infer_v(&labels_box, RuleRegion::Labels, false)
                        .or_else(|| infer_v(&body_box, RuleRegion::Body, false)),
                );

                best = None;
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
                for &i in left.iter().filter(|&&i| cover(i)) {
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
                for &i in right.iter().filter(|&&i| cover(i)) {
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
            for &(sub_w, off) in line_style
                .substrokes(width_px)
                .iter()
                .take(line_style.count())
            {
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
        let rule_order = |style: &EdgeStyle| -> u8 {
            match style {
                EdgeStyle::Rule(RulePosition::Interior(_, InteriorOrientation::Horizontal)) => 0,
                EdgeStyle::Rule(RulePosition::RowGroup) => 0,
                EdgeStyle::Rule(RulePosition::Interior(_, InteriorOrientation::Vertical)) => 1,
                EdgeStyle::Rule(RulePosition::Frame(RuleRegion::Labels, _)) => 2,
                EdgeStyle::Rule(RulePosition::Frame(RuleRegion::Header, _)) => 3,
                EdgeStyle::Rule(RulePosition::Frame(RuleRegion::Stub, _)) => 4,
                EdgeStyle::Rule(RulePosition::Frame(RuleRegion::Body, _)) => 5,
                EdgeStyle::Rule(RulePosition::Frame(RuleRegion::Summary, _)) => 6,
                EdgeStyle::Rule(RulePosition::Frame(RuleRegion::GrandSummary, _)) => 7,
                EdgeStyle::Rule(RulePosition::Frame(RuleRegion::Footer, _)) => 8,
                EdgeStyle::Rule(RulePosition::Frame(RuleRegion::All, _)) => 9,
                EdgeStyle::Cell { .. } => 10,
            }
        };
        let mut ordered: Vec<(EdgeStyle, crate::geometry::Point, crate::geometry::Point)> =
            Vec::new();
        for (style, y, x0, x1) in h_merged {
            let y = y + offset.y;
            ordered.push((
                style,
                crate::geometry::Point::new(x0 + offset.x, y),
                crate::geometry::Point::new(x1 + offset.x, y),
            ));
        }
        for (style, x, y0, y1) in v_merged {
            let x = x + offset.x;
            ordered.push((
                style,
                crate::geometry::Point::new(x, y0 + offset.y),
                crate::geometry::Point::new(x, y1 + offset.y),
            ));
        }
        ordered.sort_by_key(|(style, _, _)| rule_order(style));
        for (style, from, to) in &ordered {
            emit(scene, style, *from, *to);
        }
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
        let table_theme = &theme.table;
        let root_pt = root_text_pt(theme);

        let col_tracks: Vec<Track> = (0..n_cols as usize)
            .map(
                |c| match self.columns.get(c).and_then(|col| col.width.clone()) {
                    Some(w) => Track::Fixed(w),
                    None => Track::Auto,
                },
            )
            .collect();
        let row_tracks = vec![Track::Auto; n_rows as usize];

        let cells = &self.cells;
        let mut grid = Grid::new(col_tracks, row_tracks);
        let mut entries = Vec::with_capacity(cells.len());
        for (i, spec) in cells.iter().enumerate() {
            let id = CellId(i as u64 + 1);
            let styled = spec.shape(table_theme, theme, registry, root_pt, dpi, images);
            let (w, h) = styled.natural_size();
            grid.place_mut(
                Placement::at(spec.row + 1, spec.col + 1).span(spec.row_span, spec.col_span),
                Cell::measured(LeafMeasure { w, h }).id(id),
            );
            entries.push((id, styled));
        }
        InnerGrid { grid, entries }
    }
}

/// What a cell is, structurally. Decides which theme layer styles it
/// and which pick part it reports — a column label is a `ColumnLabel`
/// cell, not "whatever is in row 0".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableCellKind {
    /// The table's title.
    Title,
    /// The table's subtitle.
    Subtitle,
    /// The table's caption.
    Caption,
    /// A label spanning several columns, grouping them under one
    /// heading.
    Spanner,
    /// A column's heading label.
    ColumnLabel,
    /// The stub's own header cell — the corner cell above the stub
    /// columns.
    StubHead,
    /// A row-label cell in a stub column.
    Stub {
        /// 0-based body row ordinal.
        row: usize,
    },
    /// A data value.
    Body {
        /// 0-based body row ordinal.
        row: usize,
    },
    /// A group label: a full-width row above the group. The row-group
    /// rule doesn't follow the label: it claims the boundaries between
    /// rows tagged with different groups (see [`Table::row_group`]).
    RowGroup,
    /// A group label in a stub column, rowspanned over the group's
    /// rows. Styled through the same `row_group` theme layer as a
    /// full-width [`RowGroup`], but it belongs to the stub's rule
    /// region, so the stub's verticals pass between it and the
    /// neighbouring stub columns.
    StubRowGroup,
    /// A summary value, drawn after the body.
    Summary {
        /// 0-based summary row ordinal.
        row: usize,
    },
    /// A grand summary value, drawn after every summary. Its own
    /// rules region boxes each run with the theme's grand-summary
    /// frame — a double rule in the default gt look.
    GrandSummary {
        /// 0-based grand summary row ordinal.
        row: usize,
    },
    /// A footnote.
    Footnote,
}

impl TableCellKind {
    /// The pick part this cell reports.
    pub(crate) fn part(&self) -> PlotPart {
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

    /// The pick item ordinal for body, stub and summary cells — the
    /// 0-based ordinal within its section. Heading and free-text cells
    /// carry no item.
    pub(crate) fn item(&self) -> Option<u32> {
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
    /// Per-cell aesthetic overrides. Each is a fixed ([`CellAesthetic::Raw`])
    /// or scale-mapped ([`CellAesthetic::Scaled`]) value for one
    /// [`TableScaledAesthetic`] — the same layer, so the two mix freely,
    /// and a later binding of the same aesthetic wins. Sits above the
    /// structural theme.
    pub aesthetics: Vec<(TableScaledAesthetic, CellAesthetic)>,
}

/// One aesthetic value of a cell: fixed or scale-mapped, mirroring the
/// plot side's constant-vs-mapped channel split.
#[derive(Debug, Clone)]
pub enum CellAesthetic {
    /// A fixed, output-space value — a [`Value::Color`] for the color
    /// aesthetics, a [`Value::Number`] (pt) for the size ones. Bypasses
    /// scales, like a `Raw(...)` channel on a geom.
    Raw(Value),
    /// A value mapped through the scale registered under this name on
    /// the composition. Typically the cell's own value, but nothing
    /// ties it to the text — one cell can carry a row-mates' value, or
    /// every cell of a row the same one.
    Scaled(Value, String),
}

/// Resolve a family name to a [`FontFamily`]: the CSS generic names
/// map to generic families, anything else is a named family.
fn parse_font_family(s: &str) -> FontFamily {
    match s.to_ascii_lowercase().as_str() {
        "serif" => FontFamily::Serif,
        "sans-serif" | "sans" => FontFamily::SansSerif,
        "monospace" | "mono" => FontFamily::Mono,
        "cursive" => FontFamily::Cursive,
        "fantasy" => FontFamily::Fantasy,
        "system-ui" => FontFamily::SystemUi,
        _ => FontFamily::Named(vec![s.to_string()]),
    }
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

/// An aesthetic of a cell that a value can drive. Covers the whole
/// cell-level theme surface — [`RectElement`] and the text-run fields
/// of [`TextElement`] — keyed by the scale output type each maps from:
/// color-producing scales for the colors, number-producing for sizes
/// (pt, or multipliers where the theme field is relative) and font
/// weight, string-producing for the font axes and alignment, booleans
/// for decorations, a linetype for the border dash.
///
/// Deliberately not covered: `angle` / `margin` (slot-level fields the
/// cell draw path doesn't read), OpenType features and variation axes
/// (structured tag data no scale output maps to), and oblique angles
/// (a style plus a number — two values).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableScaledAesthetic {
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
    pub fn fixed(mut self, aesthetic: TableScaledAesthetic, value: impl Into<Value>) -> Self {
        self.aesthetics
            .push((aesthetic, CellAesthetic::Raw(value.into())));
        self
    }

    /// Drive one aesthetic of the cell from `value`, mapped through
    /// the scale registered under `scale` on the composition.
    pub fn scaled(
        mut self,
        aesthetic: TableScaledAesthetic,
        value: impl Into<Value>,
        scale: impl Into<String>,
    ) -> Self {
        self.aesthetics
            .push((aesthetic, CellAesthetic::Scaled(value.into(), scale.into())));
        self
    }

    /// Drive the cell's background fill from `value`, mapped through
    /// the scale registered under `scale` on the composition.
    pub fn scaled_fill(self, value: impl Into<Value>, scale: impl Into<String>) -> Self {
        self.scaled(TableScaledAesthetic::Fill, value, scale)
    }

    /// Drive the cell's text color from `value`, mapped through the
    /// scale registered under `scale` on the composition.
    pub fn scaled_color(self, value: impl Into<Value>, scale: impl Into<String>) -> Self {
        self.scaled(TableScaledAesthetic::Color, value, scale)
    }

    /// The cell's aesthetics as one [`TableCellTheme`] layer: raw
    /// values as given, scaled ones mapped through the registry. A
    /// scaled binding whose scale name isn't registered — or any
    /// binding whose value has the wrong shape for the aesthetic —
    /// contributes nothing, the same as an unresolvable geom channel.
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
            let mapped = match cell_value {
                CellAesthetic::Raw(v) => v.clone(),
                CellAesthetic::Scaled(v, name) => match registry.get(name) {
                    Some(scale) => scale.map(v),
                    None => continue,
                },
            };
            let applied = match aesthetic {
                TableScaledAesthetic::Fill => mapped.as_color().map(|c| {
                    background.fill = Some(ThemeColor::Fixed(c));
                }),
                TableScaledAesthetic::BorderColor => mapped.as_color().map(|c| {
                    background.color = Some(ThemeColor::Fixed(c));
                }),
                TableScaledAesthetic::BorderWidth => mapped.as_number().map(|pt| {
                    background.linewidth_pt = Some(Length::Abs(pt));
                }),
                TableScaledAesthetic::BorderWidthTop
                | TableScaledAesthetic::BorderWidthRight
                | TableScaledAesthetic::BorderWidthBottom
                | TableScaledAesthetic::BorderWidthLeft => mapped.as_number().map(|pt| {
                    let side = match aesthetic {
                        TableScaledAesthetic::BorderWidthTop => 0,
                        TableScaledAesthetic::BorderWidthRight => 1,
                        TableScaledAesthetic::BorderWidthBottom => 2,
                        _ => 3,
                    };
                    let sides = background.border_widths_pt.get_or_insert([None; 4]);
                    sides[side] = Some(Length::Abs(pt));
                }),
                TableScaledAesthetic::BorderLinetype => mapped.as_linetype().map(|steps| {
                    background.linetype = Some(Arc::from(steps));
                }),
                TableScaledAesthetic::CornerRadius => mapped.as_number().map(|pt| {
                    background.corner_radius = Some(Length::Abs(pt));
                }),
                TableScaledAesthetic::Color => mapped.as_color().map(|c| {
                    text.color = Some(ThemeColor::Fixed(c));
                }),
                TableScaledAesthetic::TextSize => mapped.as_number().map(|pt| {
                    text.size_pt = Some(Length::Abs(pt));
                }),
                TableScaledAesthetic::TextOutlineColor => mapped.as_color().map(|c| {
                    text.text_stroke = Some(ThemeColor::Fixed(c));
                }),
                TableScaledAesthetic::TextOutlineWidth => mapped.as_number().map(|pt| {
                    text.text_linewidth_pt = Some(Length::Abs(pt));
                }),
                TableScaledAesthetic::FontFamily => mapped.as_str().map(|s| {
                    text.font.family = Some(parse_font_family(s));
                }),
                TableScaledAesthetic::FontWeight => mapped.as_number().map(|n| {
                    text.font.weight = Some(FontWeight(n.clamp(1.0, 1000.0) as u16));
                }),
                TableScaledAesthetic::FontWidth => {
                    mapped.as_str().and_then(parse_font_width).map(|w| {
                        text.font.width = Some(w);
                    })
                }
                TableScaledAesthetic::FontStyle => {
                    mapped.as_str().and_then(parse_font_style).map(|s| {
                        text.font.style = Some(s);
                    })
                }
                TableScaledAesthetic::LineHeight => mapped.as_number().map(|m| {
                    text.lineheight = Some(Length::Rel(m));
                }),
                TableScaledAesthetic::Tracking => mapped.as_number().map(|m| {
                    text.tracking = Some(Length::Rel(m));
                }),
                TableScaledAesthetic::Underline => mapped.as_bool().map(|b| {
                    text.underline = Some(b);
                }),
                TableScaledAesthetic::Strikethrough => mapped.as_bool().map(|b| {
                    text.strikethrough = Some(b);
                }),
                TableScaledAesthetic::Align => mapped.as_str().and_then(parse_halign).map(|a| {
                    text.align = Some(a);
                }),
                TableScaledAesthetic::Valign => mapped.as_str().and_then(parse_valign).map(|v| {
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
}

impl TableCell {
    /// Resolve the cell's theme style and shape its text. This is the
    /// single point where a cell meets the theme; measure and draw
    /// both go through it, so a cell can't reserve a box styled one
    /// way and paint one styled another.
    #[allow(clippy::too_many_arguments)]
    fn shape(
        &self,
        table_theme: &TableTheme,
        theme: &Theme,
        registry: &crate::plot::scale::ScaleRegistry,
        root_pt: f64,
        dpi: f64,
        images: &Arc<crate::image_registry::ImageRegistry>,
    ) -> StyledCell {
        let pt_to_px = dpi / 72.0;
        // Padding resolves per kind: the role layers carry their own,
        // the free-text slots take theirs from the theme.
        let slot_padding = match self.kind {
            TableCellKind::Title => Some(table_theme.title_padding),
            TableCellKind::Subtitle => Some(table_theme.subtitle_padding),
            TableCellKind::Caption => Some(table_theme.caption_padding),
            TableCellKind::Footnote => Some(table_theme.footnote_padding),
            _ => None,
        };
        let (text_el, background, role_padding) = match self.kind {
            TableCellKind::Title => (
                TableTheme::resolved_text_slot(&table_theme.title, &theme.title, theme),
                None,
                None,
            ),
            TableCellKind::Subtitle => (
                TableTheme::resolved_text_slot(&table_theme.subtitle, &theme.subtitle, theme),
                None,
                None,
            ),
            TableCellKind::Caption => (
                TableTheme::resolved_text_slot(&table_theme.caption, &theme.caption, theme),
                None,
                None,
            ),
            TableCellKind::Footnote => (
                TableTheme::resolved_text_slot(&table_theme.footnote, &Element::Inherit, theme),
                None,
                None,
            ),
            TableCellKind::RowGroup | TableCellKind::StubRowGroup => {
                let r = table_theme.resolved_row_group(theme);
                (r.text, r.background, r.padding)
            }
            TableCellKind::Summary { .. } => {
                let r = table_theme.resolved_summary(theme);
                (r.text, r.background, r.padding)
            }
            TableCellKind::GrandSummary { .. } => {
                let r = table_theme.resolved_grand_summary(theme);
                (r.text, r.background, r.padding)
            }
            TableCellKind::Spanner => {
                let r = table_theme.resolved_heading(HeadingRole::Spanner, theme);
                (r.text, r.background, r.padding)
            }
            TableCellKind::ColumnLabel => {
                let r = table_theme.resolved_heading(HeadingRole::ColumnLabel, theme);
                (r.text, r.background, r.padding)
            }
            TableCellKind::StubHead => {
                let r = table_theme.resolved_heading(HeadingRole::StubHead, theme);
                (r.text, r.background, r.padding)
            }
            TableCellKind::Stub { row } => {
                let r = table_theme.resolved_stub(row, theme);
                (r.text, r.background, r.padding)
            }
            TableCellKind::Body { row } => {
                let r = table_theme.resolved_body(row, self.col as usize, theme);
                (r.text, r.background, r.padding)
            }
        };
        // The cell's own aesthetics sit above the structural cascade,
        // raw and scaled bindings in one layer.
        let aesthetics = self.aesthetics_override(registry);
        let (text_el, background, role_padding) = if let Some(o) = &aesthetics {
            let resolved = ResolvedTableCells {
                text: text_el,
                background,
                padding: role_padding,
            }
            .with_override(o);
            (resolved.text, resolved.background, resolved.padding)
        } else {
            (text_el, background, role_padding)
        };
        let margin = slot_padding
            .or(role_padding)
            .unwrap_or(table_theme.cell_padding);
        let (t, r, b, l) = margin.resolve(root_pt);
        let padding_px = (t * pt_to_px, r * pt_to_px, b * pt_to_px, l * pt_to_px);
        let Some(el) = text_el else {
            return StyledCell {
                kind: self.kind,
                row: self.row,
                run: None,
                background,
                align: HAlign::Start,
                valign: VAlign::Middle,
                color: crate::color::Color::TRANSPARENT,
                outline: None,
                padding_px,
            };
        };
        let align = self
            .align
            .or(el.align)
            .expect("text_concrete_defaults sets align");
        let valign = el.valign.expect("text_concrete_defaults sets valign");
        let style = text_style_from(&el, root_pt);
        let color = el
            .color
            .clone()
            .or_else(|| text_concrete_defaults().color.clone())
            .expect("text_concrete_defaults sets color")
            .resolve(&theme.palette);
        let outline = text_outline_from(&el, &theme.palette, dpi);
        let rich = rich_chrome_for(&el, theme, dpi, images);
        let run = ChromeRun::shape(&self.text, &style, dpi, rich.as_ref());
        // The `geom_label` padding rebalance: the top padding bumps up
        // to at least the last line's descender and the bottom shrinks
        // by the same amount, so the descender allocation below the
        // baseline moves above the ascender. The visible glyphs sit
        // centred in the cell whether or not the text descends ("men"
        // balances like "jay"), at the cost of a shallower true
        // descender's clearance to the cell edge.
        let descender = run.last_line_descender();
        let (pt, pr, pb, pl) = padding_px;
        let padding_px = (pt.max(descender), pr, (pb - descender).max(0.0), pl);
        StyledCell {
            kind: self.kind,
            row: self.row,
            run: Some(run),
            background,
            align,
            valign,
            color,
            outline,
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
    /// `None` when the cascade hid the cell's text — the background
    /// and padding still occupy their space.
    run: Option<ChromeRun>,
    background: Option<crate::plot::theme::RectElement>,
    align: HAlign,
    valign: VAlign,
    color: crate::color::Color,
    outline: Option<crate::plot::chrome::text::TextOutline>,
    /// Cell padding in pixels, `(top, right, bottom, left)`.
    padding_px: (f64, f64, f64, f64),
}

impl StyledCell {
    /// The cell's content size plus padding — the leaf measure the
    /// inner grid solves against.
    fn natural_size(&self) -> (f64, f64) {
        let (t, r, b, l) = self.padding_px;
        match &self.run {
            Some(run) => (run.width() + l + r, run.line_box_height() + t + b),
            None => (l + r, t + b),
        }
    }
}

/// A fixed-size leaf — the table's inner grid only ever solves
/// content-sized tracks, so the measure is a constant.
struct LeafMeasure {
    w: f64,
    h: f64,
}

impl Measure for LeafMeasure {
    fn width_hint(&self, _dpi: f64) -> WidthHint {
        WidthHint::Min(self.w)
    }

    fn height_at(&self, _width: f64, _dpi: f64) -> f64 {
        self.h
    }
}

/// The built inner grid plus its shaped cells, before solving. Shared
/// between the panel measure (which only needs sizes) and the draw
/// pass (which needs the runs and styles too).
struct InnerGrid {
    grid: Grid,
    entries: Vec<(CellId, StyledCell)>,
}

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
                rect,
                run: styled.run,
                background: styled.background,
                align: styled.align,
                valign: styled.valign,
                color: styled.color,
                outline: styled.outline,
                padding_px: styled.padding_px,
            });
        }
        SolvedTable::from_cells(cells)
    }

    /// The table's intrinsic minimum size: content-sized tracks at
    /// their content size, a percent-width column floored at the
    /// absolute part of its extent — it resolves against the panel
    /// being measured, which is what the caller is asking for.
    fn natural_size(&self, dpi: f64) -> (f64, f64) {
        let size = self.grid.natural_size(dpi);
        (size.width, size.height)
    }
}

/// A solved cell: its rect in the inner grid's coordinate space, its
/// shaped run, and everything the draw pass needs.
struct SolvedCell {
    rect: Rect,
    /// The grid row the cell's top edge sits in.
    row: u16,
    run: Option<ChromeRun>,
    background: Option<crate::plot::theme::RectElement>,
    align: HAlign,
    valign: VAlign,
    color: crate::color::Color,
    outline: Option<crate::plot::chrome::text::TextOutline>,
    padding_px: (f64, f64, f64, f64),
    kind: TableCellKind,
}

/// The solved table: cell rects in the inner grid's coordinate space.
/// Rule geometry is derived from the cells at draw time, edge by edge.
struct SolvedTable {
    cells: Vec<SolvedCell>,
}

impl SolvedTable {
    /// Collect the solved cells.
    fn from_cells(cells: Vec<SolvedCell>) -> Self {
        Self { cells }
    }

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
/// composition tracks size to it.
struct TableMeasure {
    inner: InnerGrid,
}

impl Measure for TableMeasure {
    fn width_hint(&self, dpi: f64) -> WidthHint {
        WidthHint::Min(self.inner.natural_size(dpi).0)
    }

    fn height_at(&self, width: f64, dpi: f64) -> f64 {
        let layout = self.inner.grid.solve(Size::new(width.max(1.0), 1.0e7), dpi);
        let mut bbox: Option<Rect> = None;
        for (id, _) in &self.inner.entries {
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
