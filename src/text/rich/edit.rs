//! Editing facade over a shaped [`RichTextRun`].
//!
//! Editing a label in place needs three things the draw pipeline does
//! not: hit-testing a point to a text position, geometry for a cursor
//! or selection, and a map from a shaped glyph back to the markdown
//! source byte that produced it. The first two come from parley's
//! editing primitives applied to the run's retained per-block layouts,
//! placed with the same line shifts the draw pass gives the glyphs; the
//! third comes from the source ranges the parser and reducer thread
//! through (see [`super::parser::parse_with_spans`] and
//! [`super::reduce::reduce_with_spans`]).
//!
//! **Positions are `(block, offset)` pairs** — a leaf-block index into
//! the run's block stack plus a byte offset into that block's text.
//! Byte offsets (not chars) because that is what parley's cursors
//! speak. Blocks stack vertically in run-local coordinates; callers
//! translate to their own space with the run's draw origin.
//!
//! **Source mapping is best-effort.** A run's source slice may be
//! longer than its text: escape backslashes, a code span's backticks
//! and entities all shape away. Within a run the mapping walks the two
//! side by side, matching each shaped character to its next occurrence
//! in the source and skipping whatever the parser dropped, so a
//! position lands next to the character it sits by rather than a fixed
//! byte count from the run's start. Where the walk cannot match a
//! character it falls back to that byte count. Either way the result is
//! snapped down to a character boundary, so it is always safe to slice
//! or insert at; it may still sit a sigil-width off when a dropped
//! sigil spells the same character as the text beside it.
//!
//! The source-mapped index is built from the run's blocks on the first
//! editing query rather than at construction, so a run that is only
//! drawn carries nothing beyond its source string.

use std::cell::OnceCell;
use std::ops::Range;

use parley::editing::{Cursor, Selection};
use parley::layout::Affinity;

use super::reduce::{BlockKind, InlineRun};
use super::run::{BlockLayout, RichBrush, RichTextRun};
use crate::geometry::Rect;

/// A position in a shaped run: leaf-block index plus a byte offset
/// into that block's text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct RichTextPos {
    /// Leaf-block index, in document order.
    pub block: usize,
    /// Byte offset into the block's text.
    pub offset: usize,
}

/// The inline style in effect at a position, flattened to the flags a
/// toolbar toggles. Derived from the resolved style: `bold` is
/// weight ≥ 600, so a heading reads bold when the sheet makes it one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct InlineStyleFlags {
    /// Weight ≥ 600.
    pub bold: bool,
    /// Italic.
    pub italic: bool,
    /// Underline.
    pub underline: bool,
    /// Strikethrough.
    pub strikethrough: bool,
    /// Raised baseline (a `^sup^` span or a theme shift).
    pub superscript: bool,
    /// Lowered baseline (a `~sub~` span or a theme shift).
    pub subscript: bool,
    /// A non-inherited colour (a `{#…}` / colour-class span or a
    /// sheet selector; the base brush itself reads false).
    pub color: bool,
}

/// What a run retains purely for editing: the markdown source, plus
/// the source-mapped index built from the blocks on first use.
pub(crate) struct EditMap {
    /// The markdown source the run was built from.
    source: String,
    /// Flattened text and global inline runs, built lazily.
    index: OnceCell<EditIndex>,
}

/// The flattened text parley shaped and its source-mapped inline runs,
/// both in run-global byte offsets.
struct EditIndex {
    /// The flattened reduced text (blocks separated by `\n\n`).
    text: String,
    /// Global-range inline runs with source slices, in text order.
    inlines: Vec<InlineRun>,
}

impl EditMap {
    /// An edit map with no source — for runs shaped from blocks that
    /// were already reduced.
    pub(crate) fn empty() -> Self {
        Self::new("")
    }

    /// An edit map over `source`; the index is built on first use.
    pub(crate) fn new(source: &str) -> Self {
        EditMap {
            source: source.to_string(),
            index: OnceCell::new(),
        }
    }
}

impl EditIndex {
    /// Rebuild the flattened text and global inline runs from the
    /// blocks' own block-local copies.
    fn from_blocks(blocks: &[BlockLayout]) -> Self {
        let len = blocks.iter().map(|b| b.text_range.end).max().unwrap_or(0);
        // Separator bytes between blocks belong to no block; any ASCII
        // keeps the buffer valid UTF-8 and every block start a boundary.
        let mut bytes = vec![b'\n'; len];
        let mut inlines = Vec::new();
        for bl in blocks {
            let range = bl.text_range.clone();
            if bl.source_text.len() == range.len() {
                bytes[range.clone()].copy_from_slice(bl.source_text.as_bytes());
            } else {
                bytes[range.clone()].fill(b' ');
            }
            inlines.extend(bl.source_inlines.iter().map(|r| InlineRun {
                range: r.range.start + range.start..r.range.end + range.start,
                source: r.source.clone(),
                style: r.style.clone(),
            }));
        }
        inlines.sort_by_key(|r| r.range.start);
        EditIndex {
            text: String::from_utf8(bytes).unwrap_or_default(),
            inlines,
        }
    }

    /// Where the parser's mapped source ends — the last run's source end.
    fn mapped_end(&self) -> usize {
        self.inlines.last().map_or(0, |r| r.source.end)
    }

    /// Map a flattened-text byte offset to a source byte offset, on a
    /// character boundary of `source`.
    fn source_at_text(&self, source: &str, off: usize) -> usize {
        // Runs are ordered and non-overlapping; find the run covering
        // `off`, or the nearest boundary when `off` sits in a gap
        // (the `\n\n` block separators belong to no run).
        // `<` (not `<=`): an offset on a run boundary belongs to the
        // run *ending* there, so a selection's end maps to that run's
        // source end rather than the next run's sigils.
        let idx = self.inlines.partition_point(|r| r.range.end < off);
        let mapped = match self.inlines.get(idx) {
            // A run's end maps to its source end even when escapes
            // made the source slice longer than the text.
            Some(run) if off >= run.range.start && off == run.range.end => run.source.end,
            Some(run) if off >= run.range.start => {
                let text = self.text.get(run.range.clone()).unwrap_or("");
                let src = source.get(run.source.clone()).unwrap_or("");
                run.source.start + source_within(text, src, off - run.range.start)
            }
            Some(run) => run.source.start,
            // Past every run — the end of the last one.
            None => self.mapped_end(),
        };
        floor_char_boundary(source, mapped)
    }

    /// Map a source byte offset back to a flattened-text byte offset,
    /// on a character boundary of the text.
    fn text_at_source(&self, source: &str, src: usize) -> usize {
        let idx = self.inlines.partition_point(|r| r.source.end <= src);
        let mapped = match self.inlines.get(idx) {
            Some(run) if src >= run.source.start => {
                let text = self.text.get(run.range.clone()).unwrap_or("");
                let slice = source.get(run.source.clone()).unwrap_or("");
                run.range.start + text_within(text, slice, src - run.source.start)
            }
            // Between runs — a paragraph break or markup the parser
            // dropped — the offset closes the run before it, so the
            // caret stays at that block's end rather than jumping to
            // the next block's start.
            Some(_) if idx > 0 => self.inlines[idx - 1].range.end,
            Some(run) => run.range.start,
            None => self.inlines.last().map_or(0, |r| r.range.end),
        };
        floor_char_boundary(&self.text, mapped)
    }
}

/// The largest character boundary of `s` at or below `i`.
fn floor_char_boundary(s: &str, i: usize) -> usize {
    let mut i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Source offset (within one run's source slice `src`) of text offset
/// `k` within the run's text: each shaped character is matched to its
/// next occurrence in the source, skipping the sigils the parser
/// dropped. Falls back to `k` itself when a character has no match.
fn source_within(text: &str, src: &str, k: usize) -> usize {
    if text == src {
        return k.min(src.len());
    }
    let mut at = 0;
    for (t, c) in text.char_indices() {
        if t >= k {
            break;
        }
        match src[at..].find(c) {
            Some(j) => at += j + c.len_utf8(),
            None => return k.min(src.len()),
        }
    }
    at
}

/// Text offset (within one run's text) of source offset `s` within the
/// run's source slice `src` — the inverse walk of [`source_within`]. An
/// offset inside dropped sigils lands before the character after them.
fn text_within(text: &str, src: &str, s: usize) -> usize {
    if text == src {
        return s.min(text.len());
    }
    let mut at = 0;
    for (t, c) in text.char_indices() {
        let Some(j) = src[at..].find(c) else {
            return s.min(text.len());
        };
        let end = at + j + c.len_utf8();
        if s < end {
            return t;
        }
        at = end;
    }
    text.len()
}

/// One of a block's shaped layouts and where it sits in the block: the
/// first-line layout, or the continuation layout below it.
#[derive(Clone, Copy)]
struct Piece<'a> {
    layout: &'a parley::Layout<RichBrush>,
    /// Y offset of the piece below the block's top.
    dy: f32,
    /// Block-text byte range the piece answers for.
    range: (usize, usize),
    /// The continuation layout rather than the first-line one.
    continuation: bool,
}

/// The layout drawing a block's first line — and, for a block with no
/// continuation layout, every line.
fn first_piece(bl: &BlockLayout) -> Piece<'_> {
    let len = bl.text_range.len();
    Piece {
        layout: &bl.layout,
        dy: 0.0,
        range: (0, continuation_split(bl).unwrap_or(len)),
        continuation: false,
    }
}

/// The continuation layout drawing a block's later lines, when the
/// block has one.
fn continuation_piece(bl: &BlockLayout) -> Option<Piece<'_>> {
    let split = continuation_split(bl)?;
    Some(Piece {
        layout: bl.continuation_layout.as_ref()?,
        dy: bl.first_line_height_px,
        range: (split, bl.text_range.len()),
        continuation: true,
    })
}

/// The piece answering for a block-text offset. An offset on the split
/// belongs to the continuation, where it draws at the line's start.
fn piece_for_offset(bl: &BlockLayout, offset: usize) -> Piece<'_> {
    match continuation_piece(bl) {
        Some(cont) if offset >= cont.range.0 => cont,
        _ => first_piece(bl),
    }
}

/// The horizontal shift the draw pass gives a line's glyphs — the
/// first-line indent or the continuation's hanging shift, and none
/// under Rtl, where the narrowed shape width already holds the gutter.
fn line_shift(bl: &BlockLayout, piece: Piece<'_>, line: usize) -> f32 {
    if bl.is_rtl {
        0.0
    } else if piece.continuation {
        bl.continuation_shift_px
    } else if bl.continuation_layout.is_some() || line == 0 {
        bl.first_line_shift_px
    } else {
        bl.continuation_shift_px
    }
}

/// The line of `layout` a layout-local y falls on, clamped to the
/// first and last lines.
fn line_at_y(layout: &parley::Layout<RichBrush>, y: f32) -> usize {
    let mut last = 0;
    for (i, line) in layout.lines().enumerate() {
        if y < line.metrics().block_max_coord {
            return i;
        }
        last = i;
    }
    last
}

impl RichTextRun {
    /// The source-mapped index, built from the blocks on first use.
    fn edit_index(&self) -> &EditIndex {
        self.edit
            .index
            .get_or_init(|| EditIndex::from_blocks(&self.blocks.borrow()))
    }

    /// The markdown source this run was built from.
    pub fn edit_source(&self) -> &str {
        &self.edit.source
    }

    /// Number of leaf blocks (paragraphs, headings, items, …) in
    /// document order.
    pub fn edit_block_count(&self) -> usize {
        self.blocks.borrow().len()
    }

    /// One block's text — the slice of the flattened stream this
    /// block shapes.
    pub fn edit_block_text(&self, block: usize) -> &str {
        let Some(range) = self
            .blocks
            .borrow()
            .get(block)
            .map(|b| b.text_range.clone())
        else {
            return "";
        };
        self.edit_index().text.get(range).unwrap_or("")
    }

    /// Top-left of a block's shaped content, run-local px.
    pub fn edit_block_origin(&self, block: usize) -> Option<(f32, f32)> {
        let blocks = self.blocks.borrow();
        blocks.get(block).map(|bl| (bl.left_px, bl.y_px))
    }

    /// The block's on-screen rect (content box), run-local px.
    pub fn edit_block_rect(&self, block: usize) -> Option<Rect> {
        let blocks = self.blocks.borrow();
        let bl = blocks.get(block)?;
        Some(Rect::new(
            bl.left_px as f64,
            bl.y_px as f64,
            (bl.left_px + bl.shape_width_px) as f64,
            (bl.y_px + bl.height_px) as f64,
        ))
    }

    /// Hit-test a run-local point to a text position. Clicks between
    /// or outside blocks snap to the vertically nearest block.
    pub fn edit_pos_from_point(&self, x: f32, y: f32) -> Option<RichTextPos> {
        let blocks = self.blocks.borrow();
        let mut best: Option<(usize, f32)> = None;
        for (i, bl) in blocks.iter().enumerate() {
            if matches!(bl.kind, BlockKind::Rule) {
                continue;
            }
            let dy = if y < bl.y_px {
                bl.y_px - y
            } else if y > bl.y_px + bl.height_px {
                y - (bl.y_px + bl.height_px)
            } else {
                0.0
            };
            if best.is_none_or(|(_, d)| dy < d) {
                best = Some((i, dy));
            }
        }
        let (i, _) = best?;
        let bl = &blocks[i];
        let local_y = y - bl.y_px;
        let piece = match continuation_piece(bl) {
            Some(cont) if local_y > bl.first_line_height_px => cont,
            _ => first_piece(bl),
        };
        let piece_y = local_y - piece.dy;
        let line = line_at_y(piece.layout, piece_y);
        let piece_x = x - bl.left_px - line_shift(bl, piece, line);
        let cursor = Cursor::from_point(piece.layout, piece_x, piece_y);
        Some(RichTextPos {
            block: i,
            offset: (piece.range.0 + cursor.index()).min(piece.range.1),
        })
    }

    /// Cursor rectangle (zero-width) at a position, run-local px.
    /// `width_px` is the caret thickness the caller wants.
    pub fn edit_cursor_rect(&self, pos: RichTextPos, width_px: f32) -> Option<Rect> {
        let blocks = self.blocks.borrow();
        let bl = blocks.get(pos.block)?;
        let piece = piece_for_offset(bl, pos.offset);
        let local = pos.offset.saturating_sub(piece.range.0);
        let cursor = Cursor::from_byte_index(piece.layout, local, Affinity::Downstream);
        let bb = cursor.geometry(piece.layout, width_px);
        let line = line_at_y(piece.layout, ((bb.y0 + bb.y1) / 2.0) as f32);
        let x = f64::from(bl.left_px + line_shift(bl, piece, line));
        let y = f64::from(bl.y_px + piece.dy);
        Some(Rect::new(x + bb.x0, y + bb.y0, x + bb.x1, y + bb.y1))
    }

    /// Cursor rectangle at a *source* byte offset — the caret query a
    /// source-editing session makes. Like [`Self::edit_cursor_rect`] on
    /// [`Self::edit_pos_at_source`], except a caret sitting in source
    /// the parser shaped away gets honest geometry: trailing spaces
    /// shape to zero advance at a line's end, so the caret would
    /// otherwise refuse to move until the next word arrives; each one
    /// advances it by the run's space width.
    pub fn edit_cursor_rect_at_source(&self, source_off: usize, width_px: f32) -> Option<Rect> {
        let pos = self.edit_pos_at_source(source_off);
        let mut rect = self.edit_cursor_rect(pos, width_px)?;
        let mapped_end = self.edit_index().mapped_end();
        // The caller's offsets index a source that may be newer than the
        // one this run was shaped from (the frame carrying an edit lands
        // after the op that made it) — never slice past our own source.
        let Some(tail) = self.edit.source.get(mapped_end..source_off) else {
            return Some(rect);
        };
        // Only a purely-whitespace tail is shaped-away source; anything
        // else (a closing sigil, say) already has its caret.
        if !tail
            .bytes()
            .all(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
        {
            return Some(rect);
        }
        let spaces = tail
            .bytes()
            .rev()
            .take_while(|b| matches!(b, b' ' | b'\t'))
            .count();
        if spaces > 0 {
            let advance = f64::from(self.space_advance_px());
            rect.x0 += spaces as f64 * advance;
            rect.x1 += spaces as f64 * advance;
        }
        Some(rect)
    }

    /// The advance of a space in this run — found by probing the shaped
    /// text for a space cluster, falling back to a quarter em when the
    /// run holds none.
    fn space_advance_px(&self) -> f32 {
        let blocks = self.blocks.borrow();
        for bl in blocks.iter().rev() {
            // Cluster ranges are layout-absolute: they index the text
            // the block's layout was shaped from.
            let text = bl.source_text.as_str();
            for line in bl.layout.lines() {
                for item in line.items() {
                    let parley::PositionedLayoutItem::GlyphRun(gr) = item else {
                        continue;
                    };
                    for cluster in gr.run().visual_clusters() {
                        let is_space = text
                            .get(cluster.text_range())
                            .is_some_and(|s| !s.is_empty() && s.trim().is_empty());
                        if !is_space {
                            continue;
                        }
                        let advance: f32 = cluster.glyphs().map(|g| g.advance).sum();
                        if advance > 0.0 {
                            return advance;
                        }
                    }
                }
            }
        }
        self.base_style.size_pt * (self.dpi as f32) / 72.0 * 0.25
    }

    /// Selection rectangles between two positions, run-local px, in
    /// paint order. Empty (but non-`None`) for a collapsed selection.
    pub fn edit_selection_rects(
        &self,
        anchor: RichTextPos,
        focus: RichTextPos,
    ) -> Option<Vec<Rect>> {
        let blocks = self.blocks.borrow();
        if anchor.block >= blocks.len() || focus.block >= blocks.len() {
            return None;
        }
        let (lo, hi) = if anchor <= focus {
            (anchor, focus)
        } else {
            (focus, anchor)
        };
        let mut out = Vec::new();
        for (i, bl) in blocks.iter().enumerate().take(hi.block + 1).skip(lo.block) {
            if matches!(bl.kind, BlockKind::Rule) {
                continue;
            }
            let len = bl.text_range.len();
            let start = if i == lo.block { lo.offset.min(len) } else { 0 };
            let end = if i == hi.block {
                hi.offset.min(len)
            } else {
                len
            };
            if start >= end {
                continue;
            }
            // Each layout only knows its own text, so a block with a
            // continuation splits the selection at the boundary.
            for piece in std::iter::once(first_piece(bl)).chain(continuation_piece(bl)) {
                let s = start.max(piece.range.0);
                let e = end.min(piece.range.1);
                if s >= e {
                    continue;
                }
                let sel = Selection::new(
                    Cursor::from_byte_index(piece.layout, s - piece.range.0, Affinity::Downstream),
                    Cursor::from_byte_index(piece.layout, e - piece.range.0, Affinity::Upstream),
                );
                let y = f64::from(bl.y_px + piece.dy);
                for (bb, line) in sel.geometry(piece.layout) {
                    let x = f64::from(bl.left_px + line_shift(bl, piece, line));
                    out.push(Rect::new(x + bb.x0, y + bb.y0, x + bb.x1, y + bb.y1));
                }
            }
        }
        Some(out)
    }

    /// Map a position pair to a source byte range (ordered). Both ends
    /// sit on character boundaries of the source.
    pub fn edit_source_range(&self, a: RichTextPos, b: RichTextPos) -> Range<usize> {
        let ga = self.global_offset(a);
        let gb = self.global_offset(b);
        let (lo, hi) = if ga <= gb { (ga, gb) } else { (gb, ga) };
        let index = self.edit_index();
        let source = &self.edit.source;
        index.source_at_text(source, lo)..index.source_at_text(source, hi)
    }

    /// The position nearest a source byte offset — where the cursor
    /// lands after a source edit, given the edit's end offset.
    pub fn edit_pos_at_source(&self, source_off: usize) -> RichTextPos {
        let index = self.edit_index();
        // A caret past everything the parser kept sits in trailing
        // source that shapes to nothing (spaces) or to an empty block
        // (blank lines — real but run-less). Either way it belongs to
        // the final block's end, not clamped into the last text run.
        if source_off > index.mapped_end() {
            let blocks = self.blocks.borrow();
            if let Some(i) = blocks
                .iter()
                .rposition(|b| !matches!(b.kind, BlockKind::Rule))
            {
                return RichTextPos {
                    block: i,
                    offset: blocks[i].text_range.len(),
                };
            }
        }
        let text_off = index.text_at_source(&self.edit.source, source_off);
        let blocks = self.blocks.borrow();
        for (i, bl) in blocks.iter().enumerate() {
            if text_off <= bl.text_range.end {
                return RichTextPos {
                    block: i,
                    offset: text_off.saturating_sub(bl.text_range.start),
                };
            }
        }
        let block = blocks.len().saturating_sub(1);
        let offset = blocks.last().map_or(0, |bl| bl.text_range.len());
        RichTextPos { block, offset }
    }

    /// The inline style in effect at a position — toolbar state.
    ///
    /// A cursor takes the style of the text it would extend: the run
    /// ending at (or containing) it, so typing after a bold word stays
    /// bold. At a block's start there is nothing before it to extend,
    /// so it takes the block's first run; an empty block has none and
    /// reads plain.
    pub fn edit_style_at(&self, pos: RichTextPos) -> InlineStyleFlags {
        let Some(block) = self
            .blocks
            .borrow()
            .get(pos.block)
            .map(|bl| bl.text_range.clone())
        else {
            return InlineStyleFlags::default();
        };
        let off = block.start + pos.offset.min(block.len());
        let inlines = &self.edit_index().inlines;
        let in_block = |r: &&InlineRun| r.range.start >= block.start && r.range.end <= block.end;
        let run = inlines
            .iter()
            .filter(in_block)
            .find(|r| r.range.start < off && off <= r.range.end)
            .or_else(|| {
                inlines
                    .iter()
                    .filter(in_block)
                    .find(|r| r.range.start == off && off < r.range.end)
            });
        let Some(run) = run else {
            return InlineStyleFlags::default();
        };
        InlineStyleFlags {
            bold: run.style.weight >= 600,
            italic: run.style.italic,
            underline: run.style.underline,
            strikethrough: run.style.strikethrough,
            superscript: run.style.baseline_pt > 0.0,
            subscript: run.style.baseline_pt < 0.0,
            color: run.style.color.is_some(),
        }
    }

    /// Flattened-text byte offset of a position.
    fn global_offset(&self, pos: RichTextPos) -> usize {
        let blocks = self.blocks.borrow();
        match blocks.get(pos.block) {
            Some(bl) => bl.text_range.start + pos.offset.min(bl.text_range.len()),
            None => {
                drop(blocks);
                self.edit_index().text.len()
            }
        }
    }
}

/// Byte offset where a block's continuation layout takes over, when
/// the block has one. `None` for single-layout blocks.
fn continuation_split(bl: &BlockLayout) -> Option<usize> {
    bl.continuation_layout
        .as_ref()
        .map(|_| bl.text_range.len() - bl.continuation_text.len())
}

#[cfg(test)]
mod tests {
    use super::super::RichTextStyleSheet;
    use super::*;
    use crate::color::Color;
    use crate::text::TextStyle;
    use agalma::palette::Palette;

    fn palette() -> Palette {
        Palette::new(
            Color::from_rgba8(255, 255, 255, 255),
            Color::from_rgba8(0, 0, 0, 255),
            Color::from_rgba8(51, 105, 232, 255),
        )
    }

    fn make(src: &str) -> RichTextRun {
        RichTextRun::new(
            src,
            &TextStyle::new(14.0),
            Color::from_rgba8(0, 0, 0, 255),
            &RichTextStyleSheet::new(),
            &palette(),
            96.0,
        )
    }

    fn make_editable(src: &str) -> RichTextRun {
        RichTextRun::new_editable(
            src,
            &TextStyle::new(14.0),
            Color::from_rgba8(0, 0, 0, 255),
            None,
            &RichTextStyleSheet::new(),
            &palette(),
            None,
            96.0,
            super::super::RichTextWidth::Natural,
            crate::image_registry::ImageRegistry::shared_empty(),
        )
    }

    fn pos(block: usize, offset: usize) -> RichTextPos {
        RichTextPos { block, offset }
    }

    #[test]
    fn a_trailing_blank_line_is_a_real_empty_block() {
        // Pulldown drops the contentless paragraph, but an editor needs
        // it: the slot reserves the line and the caret lands on it.
        let run = make_editable("foo\n\n");
        assert_eq!(run.edit_block_count(), 2);
        assert!(run.natural_height() > make("foo").natural_height());
        let end = run.edit_cursor_rect_at_source(5, 1.0).unwrap();
        let text_end = run.edit_cursor_rect_at_source(3, 1.0).unwrap();
        assert!(
            end.y0 > text_end.y0,
            "the caret drops onto the empty paragraph's line"
        );
        assert!(end.x0 <= text_end.x1, "at the new line's start");
    }

    #[test]
    fn a_trailing_space_advances_the_caret() {
        // A trailing space shapes to zero advance, but the caret still
        // moves — waiting for the next word would read as a dead key.
        let run = make("foo bar ");
        let before = run.edit_cursor_rect_at_source(7, 1.0).unwrap();
        let after = run.edit_cursor_rect_at_source(8, 1.0).unwrap();
        assert!(after.x0 > before.x0);
        assert_eq!(after.y0, before.y0);
    }

    #[test]
    fn a_caret_past_this_runs_own_source_does_not_panic() {
        // The editing session answers ops against the previous frame's
        // run: its offsets can index a source newer (longer) than the
        // one this run was shaped from. Clamp, don't slice.
        let run = make("ab");
        assert!(run.edit_cursor_rect_at_source(10, 1.0).is_some());
        assert!(run.edit_cursor_rect_at_source(usize::MAX, 1.0).is_some());
    }

    #[test]
    fn plain_text_maps_one_to_one() {
        let run = make("Hello world");
        assert_eq!(run.edit_source(), "Hello world");
        assert_eq!(run.edit_block_count(), 1);
        assert_eq!(run.edit_block_text(0), "Hello world");
        let a = RichTextPos {
            block: 0,
            offset: 0,
        };
        let b = RichTextPos {
            block: 0,
            offset: 5,
        };
        assert_eq!(run.edit_source_range(a, b), 0..5);
        assert_eq!(run.edit_pos_at_source(5), b);
    }

    #[test]
    fn bold_maps_past_the_sigils() {
        // Text "bold word"; the first run's source covers `**bold**`.
        let run = make("**bold** word");
        assert_eq!(run.edit_block_text(0), "bold word");
        let a = RichTextPos {
            block: 0,
            offset: 0,
        };
        let b = RichTextPos {
            block: 0,
            offset: 4,
        };
        assert_eq!(run.edit_source_range(a, b), 2..6);
        // The plain word maps one-to-one after the 8 sigil+text bytes.
        let w = RichTextPos {
            block: 0,
            offset: 5,
        };
        let e = RichTextPos {
            block: 0,
            offset: 9,
        };
        assert_eq!(run.edit_source_range(w, e), 9..13);
        assert!(
            run.edit_style_at(RichTextPos {
                block: 0,
                offset: 1
            })
            .bold
        );
        assert!(
            !run.edit_style_at(RichTextPos {
                block: 0,
                offset: 6
            })
            .bold
        );
    }

    #[test]
    fn blocks_keep_their_source_slices() {
        let run = make("one\n\ntwo");
        assert_eq!(run.edit_block_count(), 2);
        assert_eq!(run.edit_block_text(1), "two");
        let a = RichTextPos {
            block: 1,
            offset: 0,
        };
        let b = RichTextPos {
            block: 1,
            offset: 3,
        };
        assert_eq!(run.edit_source_range(a, b), 5..8);
        assert_eq!(run.edit_pos_at_source(5).block, 1);
    }

    #[test]
    fn escaped_braces_stay_contiguous() {
        // `{{x` renders as `{x`; the run's source covers all 3 bytes.
        let run = make("{{x");
        assert_eq!(run.edit_block_text(0), "{x");
        let a = RichTextPos {
            block: 0,
            offset: 0,
        };
        let b = RichTextPos {
            block: 0,
            offset: 2,
        };
        assert_eq!(run.edit_source_range(a, b), 0..3);
    }

    #[test]
    fn cursor_geometry_round_trips_a_position() {
        let run = make("Hello world");
        let pos = RichTextPos {
            block: 0,
            offset: 5,
        };
        let rect = run
            .edit_cursor_rect(pos, 1.5)
            .expect("cursor rect for a valid position");
        assert!(rect.height() > 5.0, "cursor stands a line tall: {rect:?}");
        // Hit-testing the rect's middle lands back near the position.
        let hit = run
            .edit_pos_from_point(
                ((rect.x0 + rect.x1) / 2.0) as f32,
                ((rect.y0 + rect.y1) / 2.0) as f32,
            )
            .expect("a block under the cursor");
        assert!(
            hit.offset.abs_diff(5) <= 1,
            "round-trip drifted: {hit:?} vs {pos:?}"
        );
    }

    #[test]
    fn a_displayed_run_measures_its_trailing_blank_lines_away() {
        // Only an editable run reserves the lines a typist opened; a
        // label that is merely drawn measures like its content.
        let run = make("foo\n\n");
        assert_eq!(run.edit_block_count(), 1);
        assert_eq!(run.natural_height(), make("foo").natural_height());
    }

    #[test]
    fn source_offsets_land_on_char_boundaries_after_an_escape() {
        // `\*éa` shapes to `*éa`: the escape makes the source one byte
        // longer, so a fixed offset from the run's start lands mid-`é`.
        let src = "\\*éa";
        let run = make(src);
        assert_eq!(run.edit_block_text(0), "*éa");
        for (a, b) in [(0, 1), (1, 3), (3, 4), (0, 4)] {
            let r = run.edit_source_range(pos(0, a), pos(0, b));
            assert!(
                src.is_char_boundary(r.start) && src.is_char_boundary(r.end),
                "{a}..{b} mapped off a boundary: {r:?}"
            );
        }
        // Each position sits by the character it sits by in the text.
        assert_eq!(run.edit_source_range(pos(0, 1), pos(0, 3)), 2..4);
        assert_eq!(run.edit_source_range(pos(0, 3), pos(0, 4)), 4..5);
        // Every source offset maps back onto a text boundary.
        let text = run.edit_block_text(0).to_string();
        for off in 0..=src.len() {
            let p = run.edit_pos_at_source(off);
            assert!(text.is_char_boundary(p.offset), "{off} → {p:?}");
        }
        assert_eq!(run.edit_pos_at_source(3), pos(0, 1));
    }

    #[test]
    fn source_offsets_land_on_char_boundaries_inside_a_code_span() {
        // A code span's source carries its backticks; the text does not.
        let src = "`éb` and `\\*é`";
        let run = make(src);
        let text = run.edit_block_text(0).to_string();
        assert_eq!(text, "éb and \\*é");
        for a in (0..=text.len()).filter(|i| text.is_char_boundary(*i)) {
            let r = run.edit_source_range(pos(0, a), pos(0, a));
            assert!(src.is_char_boundary(r.start), "{a} → {r:?}");
        }
        // Between `é` and `b`, inside the first span.
        assert_eq!(run.edit_source_range(pos(0, 2), pos(0, 2)).start, 3);
        // Before the `é` of the second span, past its backtick, the
        // literal backslash and the star.
        let before_e = text.rfind('é').unwrap();
        let src_e = src.rfind('é').unwrap();
        assert_eq!(
            run.edit_source_range(pos(0, before_e), pos(0, before_e))
                .start,
            src_e
        );
        for off in 0..=src.len() {
            let p = run.edit_pos_at_source(off);
            assert!(text.is_char_boundary(p.offset), "{off} → {p:?}");
        }
    }

    #[test]
    fn a_block_start_does_not_inherit_the_previous_blocks_style() {
        let run = make("# Head\n\nbody");
        assert!(run.edit_style_at(pos(0, 0)).bold, "the heading reads bold");
        assert!(run.edit_style_at(pos(0, 4)).bold);
        assert!(
            !run.edit_style_at(pos(1, 0)).bold,
            "the paragraph's start is the paragraph's"
        );
        assert!(!run.edit_style_at(pos(1, 2)).bold);
        // Out of range and empty blocks read plain rather than panic.
        assert_eq!(run.edit_style_at(pos(9, 0)), InlineStyleFlags::default());
        let empty = make_editable("**b**\n\n");
        assert_eq!(empty.edit_style_at(pos(1, 0)), InlineStyleFlags::default());
    }

    #[test]
    fn the_space_advance_is_read_from_every_run() {
        // The probe finds the space in the second run too: its cluster
        // ranges are already absolute.
        let run = make("**bold** a b");
        let fallback = run.base_style.size_pt * (run.dpi as f32) / 72.0 * 0.25;
        let advance = run.space_advance_px();
        assert!(advance > 0.0);
        assert_ne!(advance, fallback, "a shaped space was found");
    }

    /// A paragraph sheet with a first-line indent, so line glyphs draw
    /// shifted right of the block's left edge.
    fn indented(src: &str, width: Option<f32>) -> RichTextRun {
        let mut sheet = RichTextStyleSheet::new();
        sheet.set(
            "paragraph",
            super::super::style::StyleDelta {
                indent: Some(super::super::length::pt(30.0)),
                ..super::super::style::StyleDelta::empty()
            },
        );
        let run = RichTextRun::new(
            src,
            &TextStyle::new(14.0),
            Color::from_rgba8(0, 0, 0, 255),
            &sheet,
            &palette(),
            96.0,
        );
        if let Some(w) = width {
            run.set_max_width(w, agalma::style::HAlign::Start);
        }
        run
    }

    /// Run-local x of the first glyph the draw pass emits.
    fn first_glyph_x(run: &RichTextRun) -> f64 {
        let mut scene = crate::scene::recording::RecordingScene::default();
        super::super::draw_rich_text(
            &mut scene,
            run,
            0.0,
            0.0,
            super::super::RichAnchor::top_left(),
            crate::geometry::Affine::IDENTITY,
            crate::pick::PickId::Skip,
        );
        let offsets = run
            .layout_bounds()
            .resolve(super::super::RichAnchor::top_left());
        scene
            .ops
            .iter()
            .find_map(|op| match op {
                crate::scene::recording::Op::DrawGlyphs(g) => g.glyphs.first().map(|g| g.x),
                _ => None,
            })
            .map(|x| f64::from(x) + f64::from(offsets.ref_x))
            .expect("a glyph run")
    }

    #[test]
    fn caret_and_hit_testing_follow_the_first_line_indent() {
        let run = indented("Hello world", None);
        let caret = run.edit_cursor_rect(pos(0, 0), 1.0).unwrap();
        let glyph = first_glyph_x(&run);
        assert!(
            (caret.x0 - glyph).abs() < 1.0,
            "caret at {} but the glyph draws at {glyph}",
            caret.x0
        );
        // A click on the indent's far edge lands before the first glyph.
        let mid_y = ((caret.y0 + caret.y1) / 2.0) as f32;
        let hit = run.edit_pos_from_point(glyph as f32 + 0.5, mid_y).unwrap();
        assert_eq!(hit.offset, 0);
        let sel = run.edit_selection_rects(pos(0, 0), pos(0, 5)).unwrap();
        assert!((sel[0].x0 - glyph).abs() < 1.0, "{sel:?} vs {glyph}");
    }

    #[test]
    fn selection_spans_blocks() {
        let run = make("one\n\ntwo");
        let rects = run
            .edit_selection_rects(
                RichTextPos {
                    block: 0,
                    offset: 1,
                },
                RichTextPos {
                    block: 1,
                    offset: 2,
                },
            )
            .expect("rects for a valid selection");
        assert_eq!(rects.len(), 2, "one rect per block: {rects:?}");
        assert!(rects[1].y0 > rects[0].y1, "blocks stack: {rects:?}");
    }
}

#[cfg(test)]
mod send_probe {
    #[test]
    fn rich_text_run_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<super::RichTextRun>();
    }
}

/// Cursor movement for [`RichTextRun::edit_move`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditMove {
    /// One grapheme left (visual order).
    Left,
    /// One grapheme right (visual order).
    Right,
    /// To the previous word boundary.
    WordLeft,
    /// To the next word boundary.
    WordRight,
    /// One drawn line up, at the goal column.
    Up,
    /// One drawn line down, at the goal column.
    Down,
    /// Start of the visual line.
    LineStart,
    /// End of the visual line.
    LineEnd,
    /// Start of the whole run.
    DocumentStart,
    /// End of the whole run.
    DocumentEnd,
}

/// A line the draw pass puts on screen, for vertical caret movement.
struct DrawnLine {
    block: usize,
    /// On the block's continuation layout rather than its first-line one.
    continuation: bool,
    /// Line index within that layout.
    line: usize,
    /// Run-local top and bottom of the line box.
    y0: f32,
    y1: f32,
}

/// Every drawn line of the run's text blocks, top to bottom. A block
/// with a continuation layout draws only the first line of its
/// first-line layout, so only that one is listed for it.
fn drawn_lines(blocks: &[BlockLayout]) -> Vec<DrawnLine> {
    let mut out = Vec::new();
    for (block, bl) in blocks.iter().enumerate() {
        if matches!(bl.kind, BlockKind::Rule) {
            continue;
        }
        for piece in std::iter::once(first_piece(bl)).chain(continuation_piece(bl)) {
            let drawn = if !piece.continuation && bl.continuation_layout.is_some() {
                1
            } else {
                usize::MAX
            };
            let top = bl.y_px + piece.dy;
            for (line, l) in piece.layout.lines().enumerate().take(drawn) {
                let m = l.metrics();
                out.push(DrawnLine {
                    block,
                    continuation: piece.continuation,
                    line,
                    y0: top + m.block_min_coord,
                    y1: top + m.block_max_coord,
                });
            }
        }
    }
    out
}

/// A caret at a soft-wrapped line's end shares its byte offset with
/// the next drawn line's start, and a position carries no affinity to
/// tell the two apart — so it is drawn on the next line. Step such an
/// offset back before the line's last cluster, keeping the caret on
/// the line it was moved to.
fn keep_on_line(bl: &BlockLayout, piece: Piece<'_>, line: usize, local: usize) -> usize {
    let Some(l) = piece.layout.get(line) else {
        return local;
    };
    let range = l.text_range();
    let last_drawn = if !piece.continuation && bl.continuation_layout.is_some() {
        false
    } else {
        line + 1 >= piece.layout.len()
    };
    if last_drawn || local < range.end || range.is_empty() {
        return local;
    }
    parley::layout::Cluster::from_byte_index(piece.layout, range.end - 1)
        .map_or(range.start, |c| c.text_range().start)
        .max(range.start)
}

impl RichTextRun {
    /// Move a cursor. Movement past a block's edge hops to the next
    /// text-carrying block; movement past the run's edges saturates.
    /// Each call starts vertical movement from the caret's own column;
    /// [`Self::edit_move_with_goal`] keeps one across repeated presses.
    pub fn edit_move(&self, pos: RichTextPos, mv: EditMove) -> RichTextPos {
        self.edit_move_with_goal(pos, mv, None).0
    }

    /// Move a cursor, carrying the goal column a run of [`EditMove::Up`]
    /// / [`EditMove::Down`] presses keeps. `goal_x` is the run-local x
    /// the previous vertical move returned, or `None` to start from the
    /// caret's column. The returned goal is `Some` after a vertical
    /// move — pass it to the next one, so a caret crossing a short line
    /// returns to its column on the long line after — and `None` after
    /// any other move, which ends the run.
    pub fn edit_move_with_goal(
        &self,
        pos: RichTextPos,
        mv: EditMove,
        goal_x: Option<f32>,
    ) -> (RichTextPos, Option<f32>) {
        if matches!(mv, EditMove::Up | EditMove::Down) {
            return self.move_vertically(pos, mv == EditMove::Down, goal_x);
        }
        let blocks = self.blocks.borrow();
        let n = blocks.len();
        if n == 0 {
            return (
                RichTextPos {
                    block: 0,
                    offset: 0,
                },
                None,
            );
        }
        let text_block = |i: usize| !matches!(blocks[i].kind, BlockKind::Rule);
        let moved = match mv {
            EditMove::DocumentStart => {
                let i = (0..n).find(|&i| text_block(i)).unwrap_or(0);
                RichTextPos {
                    block: i,
                    offset: 0,
                }
            }
            EditMove::DocumentEnd => {
                let i = (0..n).rev().find(|&i| text_block(i)).unwrap_or(0);
                RichTextPos {
                    block: i,
                    offset: blocks[i].text_range.len(),
                }
            }
            EditMove::LineStart | EditMove::LineEnd => {
                let Some(bl) = blocks.get(pos.block) else {
                    return (pos, None);
                };
                // The drawn line: a continuation layout's lines are its
                // own, and a first-line layout followed by one draws only
                // its first line.
                let piece = piece_for_offset(bl, pos.offset);
                let local = pos.offset.saturating_sub(piece.range.0);
                let sel = Selection::from_byte_index(piece.layout, local, Affinity::Downstream);
                let local = if mv == EditMove::LineStart {
                    sel.line_start(piece.layout, false).focus().index()
                } else {
                    let focus = sel.line_end(piece.layout, false).focus();
                    let bb = focus.geometry(piece.layout, 0.0);
                    let line = line_at_y(piece.layout, ((bb.y0 + bb.y1) / 2.0) as f32);
                    keep_on_line(bl, piece, line, focus.index())
                };
                RichTextPos {
                    block: pos.block,
                    offset: (piece.range.0 + local).min(piece.range.1),
                }
            }
            _ => {
                let Some(bl) = blocks.get(pos.block) else {
                    return (pos, None);
                };
                // Horizontal steps walk the first-line layout, which
                // shapes the block's whole text: it has no edge at a
                // continuation split for the caret to stall against.
                let layout = &bl.layout;
                let sel = Selection::from_byte_index(layout, pos.offset, Affinity::Downstream);
                let step = |sel: Selection| match mv {
                    EditMove::Left => sel.previous_visual(layout, false),
                    EditMove::Right => sel.next_visual(layout, false),
                    EditMove::WordLeft => sel.previous_visual_word(layout, false),
                    _ => sel.next_visual_word(layout, false),
                };
                // At a soft wrap parley's first step only flips the
                // caret's affinity — same offset, other line — which a
                // position cannot express; take the step after it.
                let mut moved = step(sel);
                if moved.focus().index() == pos.offset {
                    moved = step(moved);
                }
                let block_len = bl.text_range.len();
                let new_offset = moved.focus().index().min(block_len);
                let forward = matches!(mv, EditMove::Right | EditMove::WordRight);
                // Saturating at a block's edge hops to the neighbour.
                if new_offset == pos.offset && forward && pos.offset >= block_len {
                    if let Some(next) = (pos.block + 1..n).find(|&i| text_block(i)) {
                        return (
                            RichTextPos {
                                block: next,
                                offset: 0,
                            },
                            None,
                        );
                    }
                }
                if new_offset == pos.offset && !forward && pos.offset == 0 {
                    if let Some(prev) = (0..pos.block).rev().find(|&i| text_block(i)) {
                        return (
                            RichTextPos {
                                block: prev,
                                offset: blocks[prev].text_range.len(),
                            },
                            None,
                        );
                    }
                }
                RichTextPos {
                    block: pos.block,
                    offset: new_offset,
                }
            }
        };
        (moved, None)
    }

    /// One drawn line up or down at the goal column, crossing block and
    /// continuation boundaries alike. Past the first line the caret goes
    /// to the run's start, past the last to its end.
    fn move_vertically(
        &self,
        pos: RichTextPos,
        down: bool,
        goal_x: Option<f32>,
    ) -> (RichTextPos, Option<f32>) {
        let Some(caret) = self.edit_cursor_rect(pos, 0.0) else {
            return (pos, goal_x);
        };
        let goal = goal_x.unwrap_or(caret.x0 as f32);
        let blocks = self.blocks.borrow();
        let lines = drawn_lines(&blocks);
        let cy = ((caret.y0 + caret.y1) / 2.0) as f32;
        let distance = |l: &DrawnLine| {
            if cy < l.y0 {
                l.y0 - cy
            } else if cy > l.y1 {
                cy - l.y1
            } else {
                0.0
            }
        };
        let current = lines
            .iter()
            .enumerate()
            .filter(|(_, l)| l.block == pos.block)
            .min_by(|(_, a), (_, b)| distance(a).total_cmp(&distance(b)))
            .map(|(i, _)| i);
        let Some(current) = current else {
            return (pos, Some(goal));
        };
        let target = if down {
            current + 1
        } else {
            match current.checked_sub(1) {
                Some(t) => t,
                None => usize::MAX,
            }
        };
        let Some(tl) = lines.get(target) else {
            drop(blocks);
            let edge = if down {
                EditMove::DocumentEnd
            } else {
                EditMove::DocumentStart
            };
            return (self.edit_move(pos, edge), Some(goal));
        };
        let bl = &blocks[tl.block];
        let piece = if tl.continuation {
            continuation_piece(bl).unwrap_or_else(|| first_piece(bl))
        } else {
            first_piece(bl)
        };
        let local_y = (tl.y0 + tl.y1) / 2.0 - bl.y_px - piece.dy;
        let local_x = goal - bl.left_px - line_shift(bl, piece, tl.line);
        let cursor = Cursor::from_point(piece.layout, local_x, local_y);
        let local = keep_on_line(bl, piece, tl.line, cursor.index());
        (
            RichTextPos {
                block: tl.block,
                offset: (piece.range.0 + local).min(piece.range.1),
            },
            Some(goal),
        )
    }
}

#[cfg(test)]
mod move_tests {
    use super::super::RichTextStyleSheet;
    use super::*;
    use crate::color::Color;
    use crate::text::TextStyle;
    use agalma::palette::Palette;

    fn make(src: &str) -> RichTextRun {
        RichTextRun::new(
            src,
            &TextStyle::new(14.0),
            Color::from_rgba8(0, 0, 0, 255),
            &RichTextStyleSheet::new(),
            &Palette::new(
                Color::from_rgba8(255, 255, 255, 255),
                Color::from_rgba8(0, 0, 0, 255),
                Color::from_rgba8(51, 105, 232, 255),
            ),
            96.0,
        )
    }

    fn pos(block: usize, offset: usize) -> RichTextPos {
        RichTextPos { block, offset }
    }

    /// A wrapped paragraph with a first-line indent: its first line and
    /// the rest shape as separate layouts.
    fn split_run() -> (RichTextRun, usize) {
        let mut sheet = RichTextStyleSheet::new();
        sheet.set(
            "paragraph",
            super::super::style::StyleDelta {
                indent: Some(super::super::length::pt(30.0)),
                ..super::super::style::StyleDelta::empty()
            },
        );
        let run = RichTextRun::new(
            "alpha bravo charlie delta echo foxtrot golf hotel india juliet",
            &TextStyle::new(14.0),
            Color::from_rgba8(0, 0, 0, 255),
            &sheet,
            &Palette::new(
                Color::from_rgba8(255, 255, 255, 255),
                Color::from_rgba8(0, 0, 0, 255),
                Color::from_rgba8(51, 105, 232, 255),
            ),
            96.0,
        );
        run.set_max_width(160.0, agalma::style::HAlign::Start);
        let split = continuation_split(&run.blocks.borrow()[0]).expect("a continuation layout");
        (run, split)
    }

    #[test]
    fn left_crosses_back_over_a_continuation_split() {
        let (run, split) = split_run();
        let landed = run.edit_move(pos(0, split), EditMove::Left);
        assert!(landed.offset < split, "stuck at the split: {landed:?}");
        // …and Right comes back to it.
        assert_eq!(run.edit_move(landed, EditMove::Right), pos(0, split));
    }

    #[test]
    fn up_from_the_first_continuation_line_reaches_the_first_line() {
        let (run, split) = split_run();
        let start = pos(0, split + 2);
        let first = run.edit_cursor_rect(pos(0, 0), 1.0).unwrap();
        let landed = run.edit_move(start, EditMove::Up);
        assert_eq!(landed.block, 0);
        assert!(landed.offset < split, "landed on {landed:?}");
        let rect = run.edit_cursor_rect(landed, 1.0).unwrap();
        assert_eq!(rect.y0, first.y0, "on the drawn first line");
    }

    #[test]
    fn down_from_the_first_line_lands_on_the_drawn_continuation() {
        let (run, split) = split_run();
        let cont_top = run.edit_cursor_rect(pos(0, split), 1.0).unwrap();
        let from = pos(0, 3);
        let landed = run.edit_move(from, EditMove::Down);
        assert!(landed.offset >= split, "landed on {landed:?}");
        let rect = run.edit_cursor_rect(landed, 1.0).unwrap();
        assert_eq!(rect.y0, cont_top.y0, "on the continuation's first line");
        // At the column it left — within a glyph's width.
        let was = run.edit_cursor_rect(from, 1.0).unwrap();
        assert!((rect.x0 - was.x0).abs() < 10.0, "{rect:?} vs {was:?}");
    }

    #[test]
    fn repeated_vertical_moves_keep_the_goal_column() {
        let run = make("a long first line\n\nab\n\na long third line");
        let from = pos(0, 15);
        let col = run.edit_cursor_rect(from, 1.0).unwrap().x0;
        let (mid, goal) = run.edit_move_with_goal(from, EditMove::Down, None);
        assert_eq!(mid, pos(1, 2), "clamped to the short line's end");
        let (last, _) = run.edit_move_with_goal(mid, EditMove::Down, goal);
        assert_eq!(last.block, 2);
        let x = run.edit_cursor_rect(last, 1.0).unwrap().x0;
        assert!((x - col).abs() < 10.0, "back at column {col}, got {x}");
        // Without the goal the column is the short line's.
        let lost = run.edit_move(mid, EditMove::Down);
        assert!(lost.offset < last.offset, "{lost:?} vs {last:?}");
        // A horizontal move ends the run.
        assert_eq!(run.edit_move_with_goal(mid, EditMove::Left, goal).1, None);
    }

    #[test]
    fn right_at_block_end_hops_to_next_block() {
        let run = make("one\n\ntwo");
        let end = RichTextPos {
            block: 0,
            offset: 3,
        };
        let landed = run.edit_move(end, EditMove::Right);
        assert_eq!(
            landed,
            RichTextPos {
                block: 1,
                offset: 0
            }
        );
        assert_eq!(
            run.edit_move(
                RichTextPos {
                    block: 1,
                    offset: 0
                },
                EditMove::Left
            ),
            end
        );
    }

    #[test]
    fn edges_saturate() {
        let run = make("one");
        let start = RichTextPos {
            block: 0,
            offset: 0,
        };
        assert_eq!(run.edit_move(start, EditMove::Left), start);
        assert_eq!(
            run.edit_move(start, EditMove::DocumentEnd),
            RichTextPos {
                block: 0,
                offset: 3
            }
        );
        assert_eq!(
            run.edit_move(
                RichTextPos {
                    block: 0,
                    offset: 3
                },
                EditMove::DocumentStart
            ),
            start
        );
    }

    #[test]
    fn word_range_covers_the_word_from_any_offset_inside_it() {
        let run = make("hello brave world");
        // "brave" spans 6..11: start, middle and last grapheme all
        // report the whole word, as a double-click anywhere on it must.
        for off in [6usize, 8, 10] {
            let (a, b) = run
                .edit_word_range(RichTextPos {
                    block: 0,
                    offset: off,
                })
                .unwrap();
            assert_eq!((a.offset, b.offset), (6, 11), "from offset {off}");
        }
    }

    #[test]
    fn word_movement_crosses_words() {
        let run = make("foo bar");
        let landed = run.edit_move(
            RichTextPos {
                block: 0,
                offset: 0,
            },
            EditMove::WordRight,
        );
        assert!(landed.offset >= 3, "moved past 'foo': {landed:?}");
    }
}

impl RichTextRun {
    /// The word under a position, as block-text offsets — for
    /// double-click selection. `None` when the position names no block
    /// or no shaped text.
    pub fn edit_word_range(&self, pos: RichTextPos) -> Option<(RichTextPos, RichTextPos)> {
        self.range_helper(pos, false)
    }

    /// The visual line under a position, as block-text offsets — for
    /// triple-click selection. `None` when the position names no block.
    pub fn edit_line_range(&self, pos: RichTextPos) -> Option<(RichTextPos, RichTextPos)> {
        self.range_helper(pos, true)
    }

    /// The word or drawn line around `pos`.
    fn range_helper(&self, pos: RichTextPos, line: bool) -> Option<(RichTextPos, RichTextPos)> {
        let blocks = self.blocks.borrow();
        let bl = blocks.get(pos.block)?;
        let at = |offset: usize| RichTextPos {
            block: pos.block,
            offset,
        };
        if line {
            // The drawn line: the continuation layout's own lines, or
            // the first-line layout's first line when one follows it.
            let piece = piece_for_offset(bl, pos.offset);
            let local = pos.offset.saturating_sub(piece.range.0);
            let sel = Selection::from_byte_index(piece.layout, local, Affinity::Downstream)
                .line_start(piece.layout, false)
                .line_end(piece.layout, true);
            let r = sel.text_range();
            let end = (piece.range.0 + r.end).min(piece.range.1);
            return Some((at(piece.range.0 + r.start), at(end)));
        }
        // Words come from the first-line layout, which shapes the whole
        // block, so a word straddling a continuation split stays whole.
        // Expand from the byte index itself: re-hit-testing the
        // position's reconstructed point buys nothing and costs a
        // cluster's accuracy at grapheme boundaries.
        let layout = &bl.layout;
        // Selection::word_from_point's walk, seeded by byte index.
        let mut cluster = parley::layout::Cluster::from_byte_index(layout, pos.offset)?;
        if !cluster.is_word_boundary() {
            if let Some(prev) = cluster.previous_logical_word() {
                cluster = prev;
            }
        }
        let anchor =
            Cursor::from_byte_index(layout, cluster.text_range().start, Affinity::Downstream);
        let focus = anchor.next_logical_word(layout);
        Some((at(anchor.index()), at(focus.index())))
    }
}
