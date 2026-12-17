//! Editing facade over a shaped [`RichTextRun`].
//!
//! The viewer's in-render label editor needs three things the draw
//! pipeline never did: hit-testing a point to a text position, geometry
//! for a cursor or selection, and a map from a shaped glyph back to the
//! markdown source byte that produced it. The first two come from
//! parley's editing primitives applied to the run's retained per-block
//! layouts; the third comes from the source ranges the parser and
//! reducer thread through (see [`super::parser::parse_with_spans`] and
//! [`super::reduce::reduce_with_spans`]).
//!
//! **Positions are `(block, offset)` pairs** — a leaf-block index into
//! the run's block stack plus a byte offset into that block's text.
//! Byte offsets (not chars) because that is what parley's cursors
//! speak. Blocks stack vertically in run-local coordinates; callers
//! translate to their own space with the run's draw origin.
//!
//! **Source mapping is best-effort.** A run's source slice may cover
//! markdown sigils (escape backslashes, span heads) when its text was
//! un-escaped, so intra-run mapping interpolates linearly. Insertions
//! land on a legal byte offset; they may land a sigil-width off when
//! the clicked glyph sat next to an escape.

use std::ops::Range;

use parley::editing::{Cursor, Selection};
use parley::layout::Affinity;

use super::reduce::InlineRun;
use super::run::{BlockLayout, RichTextRun};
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

/// What a run retains purely for editing: the markdown source, the
/// flattened text parley shaped, and the source-mapped inline runs.
/// Block geometry is read from the run's block layouts themselves.
pub(crate) struct EditMap {
    /// The markdown source the run was built from.
    pub(crate) source: String,
    /// The flattened reduced text (blocks separated by `\n\n`).
    pub(crate) text: String,
    /// Global-range inline runs with source slices.
    pub(crate) inlines: Vec<InlineRun>,
}

impl EditMap {
    pub(crate) fn empty() -> Self {
        EditMap {
            source: String::new(),
            text: String::new(),
            inlines: Vec::new(),
        }
    }

    /// Map a flattened-text byte offset to a source byte offset.
    fn source_at_text(&self, off: usize) -> usize {
        // Runs are ordered and non-overlapping; find the run covering
        // `off`, or the nearest boundary when `off` sits in a gap
        // (the `\n\n` block separators belong to no run).
        // `<` (not `<=`): an offset on a run boundary belongs to the
        // run *ending* there, so a selection's end maps to that run's
        // source end rather than the next run's sigils.
        let idx = self.inlines.partition_point(|r| r.range.end < off);
        if let Some(run) = self.inlines.get(idx) {
            if off >= run.range.start {
                // A run's end maps to its source end even when escapes
                // made the source slice longer than the text.
                if off == run.range.end {
                    return run.source.end;
                }
                let within = (off - run.range.start).min(run.source.len());
                return run.source.start + within;
            }
            return run.source.start;
        }
        // Past every run — the end of the last one.
        self.inlines.last().map_or(0, |r| r.source.end)
    }

    /// Map a source byte offset back to a flattened-text byte offset.
    fn text_at_source(&self, src: usize) -> usize {
        let idx = self.inlines.partition_point(|r| r.source.end <= src);
        if let Some(run) = self.inlines.get(idx) {
            if src >= run.source.start {
                let within = (src - run.source.start).min(run.range.len());
                return run.range.start + within;
            }
            return run.range.start;
        }
        self.inlines.last().map_or(0, |r| r.range.end)
    }
}

impl RichTextRun {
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
        let blocks = self.blocks.borrow();
        let Some(bl) = blocks.get(block) else {
            return "";
        };
        self.edit.text.get(bl.text_range.clone()).unwrap_or("")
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
            if matches!(bl.kind, super::reduce::BlockKind::Rule) {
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
        let local_x = x - bl.left_px;
        let local_y = y - bl.y_px;
        Some(match continuation_split(bl) {
            Some(split) if local_y > bl.first_line_height_px => {
                let cursor = Cursor::from_point(
                    bl.continuation_layout.as_ref().unwrap(),
                    local_x,
                    local_y - bl.first_line_height_px,
                );
                RichTextPos {
                    block: i,
                    offset: split + cursor.index(),
                }
            }
            _ => {
                let cursor = Cursor::from_point(&bl.layout, local_x, local_y);
                RichTextPos {
                    block: i,
                    offset: cursor.index(),
                }
            }
        })
    }

    /// Cursor rectangle (zero-width) at a position, run-local px.
    /// `width_px` is the caret thickness the caller wants.
    pub fn edit_cursor_rect(&self, pos: RichTextPos, width_px: f32) -> Option<Rect> {
        let blocks = self.blocks.borrow();
        let bl = blocks.get(pos.block)?;
        let (layout, dy, local) = layout_for_offset(bl, pos.offset);
        let cursor = Cursor::from_byte_index(layout, local, Affinity::Downstream);
        let bb = cursor.geometry(layout, width_px);
        Some(Rect::new(
            bl.left_px as f64 + bb.x0,
            (bl.y_px + dy) as f64 + bb.y0,
            bl.left_px as f64 + bb.x1,
            (bl.y_px + dy) as f64 + bb.y1,
        ))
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
        let mapped_end = self.edit.inlines.last().map_or(0, |r| r.source.end);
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
            for line in bl.layout.lines() {
                for item in line.items() {
                    let parley::PositionedLayoutItem::GlyphRun(gr) = item else {
                        continue;
                    };
                    let run = gr.run();
                    // Cluster ranges index the run's slice of the
                    // block's text; rebase through the run's own range.
                    let Some(text) = self.edit.text.get(bl.text_range.clone()) else {
                        continue;
                    };
                    let base = run.text_range().start;
                    for cluster in run.visual_clusters() {
                        let range = cluster.text_range();
                        let is_space = text
                            .get(base + range.start..base + range.end)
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
            if matches!(bl.kind, super::reduce::BlockKind::Rule) {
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
            // Split at the continuation boundary when the block has
            // one: each layout only knows its own text.
            let split = continuation_split(bl).unwrap_or(len);
            let pieces: [(
                Option<&parley::Layout<super::run::RichBrush>>,
                f32,
                usize,
                usize,
            ); 2] = [
                (Some(&bl.layout), 0.0, 0, split),
                (
                    bl.continuation_layout.as_ref(),
                    bl.first_line_height_px,
                    split,
                    bl.continuation_text.len(),
                ),
            ];
            for (layout, dy, base, piece_len) in pieces {
                let Some(layout) = layout else { continue };
                let s = start.saturating_sub(base).min(piece_len);
                let e = end.saturating_sub(base).min(piece_len);
                if s >= e || (base == split && end <= split) || (base == 0 && start >= split) {
                    continue;
                }
                let sel = Selection::new(
                    Cursor::from_byte_index(layout, s, Affinity::Downstream),
                    Cursor::from_byte_index(layout, e, Affinity::Upstream),
                );
                for (bb, _) in sel.geometry(layout) {
                    out.push(Rect::new(
                        bl.left_px as f64 + bb.x0,
                        (bl.y_px + dy) as f64 + bb.y0,
                        bl.left_px as f64 + bb.x1,
                        (bl.y_px + dy) as f64 + bb.y1,
                    ));
                }
            }
        }
        Some(out)
    }

    /// Map a position pair to a source byte range (ordered).
    pub fn edit_source_range(&self, a: RichTextPos, b: RichTextPos) -> Range<usize> {
        let ga = self.global_offset(a);
        let gb = self.global_offset(b);
        let (lo, hi) = if ga <= gb { (ga, gb) } else { (gb, ga) };
        self.edit.source_at_text(lo)..self.edit.source_at_text(hi)
    }

    /// The position nearest a source byte offset — where the cursor
    /// lands after a source edit, given the edit's end offset.
    pub fn edit_pos_at_source(&self, source_off: usize) -> RichTextPos {
        // A caret past everything the parser kept sits in trailing
        // source that shapes to nothing (spaces) or to an empty block
        // (blank lines — real but run-less). Either way it belongs to
        // the final block's end, not clamped into the last text run.
        let mapped_end = self.edit.inlines.last().map_or(0, |r| r.source.end);
        if source_off > mapped_end {
            let blocks = self.blocks.borrow();
            if let Some(i) = blocks
                .iter()
                .rposition(|b| !matches!(b.kind, super::reduce::BlockKind::Rule))
            {
                return RichTextPos {
                    block: i,
                    offset: blocks[i].text_range.len(),
                };
            }
        }
        let text_off = self.edit.text_at_source(source_off);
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
    pub fn edit_style_at(&self, pos: RichTextPos) -> InlineStyleFlags {
        let off = self.global_offset(pos);
        // A cursor at a run boundary takes the style of the text it
        // would extend — the run *ending* there, matching how typing
        // feels.
        let idx = self.edit.inlines.partition_point(|r| r.range.end <= off);
        // A cursor at a run's start extends the text before it, so it
        // takes the previous run's style — except at offset 0.
        let idx = match self.edit.inlines.get(idx) {
            Some(r) if off == r.range.start && off > 0 => idx - 1,
            Some(_) => idx,
            None => idx.saturating_sub(1),
        };
        let Some(run) = self.edit.inlines.get(idx) else {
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
            None => self.edit.text.len(),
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

/// The layout answering for a byte offset, with the y-shift and
/// rebased offset a caller must apply. First line lives in `layout`,
/// the remainder in `continuation_layout` when present.
fn layout_for_offset(
    bl: &BlockLayout,
    offset: usize,
) -> (&parley::Layout<super::run::RichBrush>, f32, usize) {
    match continuation_split(bl) {
        Some(split) if offset >= split => (
            bl.continuation_layout.as_ref().unwrap(),
            bl.first_line_height_px,
            offset - split,
        ),
        _ => (&bl.layout, 0.0, offset),
    }
}

#[cfg(test)]
mod tests {
    use super::super::RichTextStyleSheet;
    use super::*;
    use crate::color::Color;
    use crate::plot::theme::Palette;
    use crate::text::TextStyle;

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

    #[test]
    fn a_trailing_blank_line_is_a_real_empty_block() {
        // Pulldown drops the contentless paragraph, but an editor needs
        // it: the slot reserves the line and the caret lands on it.
        let run = make("foo\n\n");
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
    fn debug_selection() {
        let run = make("one\n\ntwo");
        let blocks = run.blocks.borrow();
        for (i, bl) in blocks.iter().enumerate() {
            eprintln!(
                "block {i}: range {:?} kind {:?} y {} h {} layout_len {}",
                bl.text_range,
                bl.kind,
                bl.y_px,
                bl.height_px,
                bl.layout.len()
            );
        }
        drop(blocks);
        let rects = run.edit_selection_rects(
            RichTextPos {
                block: 0,
                offset: 1,
            },
            RichTextPos {
                block: 1,
                offset: 2,
            },
        );
        eprintln!("rects: {rects:?}");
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
    /// To the previous/next word boundary.
    WordLeft,
    /// To the next word boundary.
    WordRight,
    /// One line up/down, keeping the goal column.
    Up,
    /// One line down, keeping the goal column.
    Down,
    /// Start/end of the visual line.
    LineStart,
    /// End of the visual line.
    LineEnd,
    /// Start/end of the whole run.
    DocumentStart,
    /// End of the whole run.
    DocumentEnd,
}

impl RichTextRun {
    /// Move a cursor. Movement past a block's edge hops to the next
    /// text-carrying block; movement past the run's edges saturates.
    pub fn edit_move(&self, pos: RichTextPos, mv: EditMove) -> RichTextPos {
        let blocks = self.blocks.borrow();
        let n = blocks.len();
        if n == 0 {
            return RichTextPos {
                block: 0,
                offset: 0,
            };
        }
        let text_block = |i: usize, blocks: &Vec<BlockLayout>| -> bool {
            !matches!(blocks[i].kind, super::reduce::BlockKind::Rule)
        };
        match mv {
            EditMove::DocumentStart => {
                let i = (0..n).find(|&i| text_block(i, &blocks)).unwrap_or(0);
                RichTextPos {
                    block: i,
                    offset: 0,
                }
            }
            EditMove::DocumentEnd => {
                let i = (0..n).rev().find(|&i| text_block(i, &blocks)).unwrap_or(0);
                RichTextPos {
                    block: i,
                    offset: blocks[i].text_range.len(),
                }
            }
            _ => {
                let Some(bl) = blocks.get(pos.block) else {
                    return pos;
                };
                let (layout, _, local) = layout_for_offset(bl, pos.offset);
                let sel = Selection::from_byte_index(layout, local, Affinity::Downstream);
                let moved = match mv {
                    EditMove::Left => sel.previous_visual(layout, false),
                    EditMove::Right => sel.next_visual(layout, false),
                    EditMove::WordLeft => sel.previous_visual_word(layout, false),
                    EditMove::WordRight => sel.next_visual_word(layout, false),
                    EditMove::Up => sel.previous_line(layout, false),
                    EditMove::Down => sel.next_line(layout, false),
                    EditMove::LineStart => sel.line_start(layout, false),
                    EditMove::LineEnd => sel.line_end(layout, false),
                    _ => unreachable!(),
                };
                let new_local = moved.focus().index();
                // Rebase back into block-text offsets, then hop blocks
                // when the move saturated at a piece edge.
                let piece_base = match continuation_split(bl) {
                    Some(split) if pos.offset >= split => split,
                    _ => 0,
                };
                let mut new_offset = piece_base + new_local;
                let block_len = bl.text_range.len();
                if mv == EditMove::Right && new_offset == pos.offset && pos.offset >= block_len {
                    if let Some(next) = (pos.block + 1..n).find(|&i| text_block(i, &blocks)) {
                        return RichTextPos {
                            block: next,
                            offset: 0,
                        };
                    }
                }
                if mv == EditMove::Left && new_offset == pos.offset && pos.offset == 0 {
                    if let Some(prev) = (0..pos.block).rev().find(|&i| text_block(i, &blocks)) {
                        return RichTextPos {
                            block: prev,
                            offset: blocks[prev].text_range.len(),
                        };
                    }
                }
                // Up past the first line / Down past the last hops too.
                if mv == EditMove::Up && new_offset == pos.offset && pos.block > 0 {
                    if let Some(prev) = (0..pos.block).rev().find(|&i| text_block(i, &blocks)) {
                        return RichTextPos {
                            block: prev,
                            offset: blocks[prev].text_range.len(),
                        };
                    }
                }
                if mv == EditMove::Down && new_offset == pos.offset && pos.block + 1 < n {
                    if let Some(next) = (pos.block + 1..n).find(|&i| text_block(i, &blocks)) {
                        return RichTextPos {
                            block: next,
                            offset: 0,
                        };
                    }
                }
                new_offset = new_offset.min(block_len);
                RichTextPos {
                    block: pos.block,
                    offset: new_offset,
                }
            }
        }
    }
}

#[cfg(test)]
mod move_tests {
    use super::super::RichTextStyleSheet;
    use super::*;
    use crate::color::Color;
    use crate::plot::theme::Palette;
    use crate::text::TextStyle;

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
    /// double-click selection.
    pub fn edit_word_range(&self, pos: RichTextPos) -> Option<(RichTextPos, RichTextPos)> {
        Some(self.range_helper(pos, false))
    }

    /// The visual line under a position, as block-text offsets — for
    /// triple-click selection.
    pub fn edit_line_range(&self, pos: RichTextPos) -> Option<(RichTextPos, RichTextPos)> {
        Some(self.range_helper(pos, true))
    }

    fn range_helper(&self, pos: RichTextPos, line: bool) -> (RichTextPos, RichTextPos) {
        let blocks = self.blocks.borrow();
        let Some(bl) = blocks.get(pos.block) else {
            return (pos, pos);
        };
        // `local` is the offset rebased onto the layout answering for it
        // (a continuation layout starts at its split); results rebase
        // back with `pos.offset - local`.
        let (layout, _, local) = layout_for_offset(bl, pos.offset);
        let base = pos.offset - local;
        // Expand from the byte index itself: re-hit-testing the
        // position's reconstructed point buys nothing and costs a
        // cluster's accuracy at grapheme boundaries.
        let sel = if line {
            Selection::from_byte_index(layout, local, Affinity::Downstream)
                .line_start(layout, false)
                .line_end(layout, true)
        } else {
            // Selection::word_from_point's walk, seeded by byte index.
            let Some(mut cluster) = parley::layout::Cluster::from_byte_index(layout, local) else {
                return (pos, pos);
            };
            if !cluster.is_word_boundary() {
                if let Some(prev) = cluster.previous_logical_word() {
                    cluster = prev;
                }
            }
            let anchor =
                Cursor::from_byte_index(layout, cluster.text_range().start, Affinity::Downstream);
            let focus = anchor.next_logical_word(layout);
            return (
                RichTextPos {
                    block: pos.block,
                    offset: base + anchor.index(),
                },
                RichTextPos {
                    block: pos.block,
                    offset: base + focus.index(),
                },
            );
        };
        let r = sel.text_range();
        (
            RichTextPos {
                block: pos.block,
                offset: base + r.start,
            },
            RichTextPos {
                block: pos.block,
                offset: base + r.end,
            },
        )
    }
}
