//! Draw a shaped [`RichTextRun`] into a
//! `SceneBuilder`: block backgrounds and borders first, then list
//! markers, then the glyph runs with their span chrome and
//! decorations.

use std::ops::Range;

use parley::PositionedLayoutItem;

use super::anchor::RichAnchor;
use super::border::emit_block_paint;
use super::image::{emit_object, object_for_box, ObjectLayout};
use super::reduce::{BaselineRun, InlineRun, LinkRun};
use super::run::{BlockLayout, MarkerLayout, RichBrush, RichTextRun};
use super::shape::pt_to_px;
use super::style::ResolvedStyle;
use crate::brush::Brush;
use crate::color::Color;
use crate::geometry::Affine;
use crate::pick::PickId;
use crate::scene::{Decorations, Font, GlyphRun, Rule, SceneBuilder, TextGroup, TextSource};
use crate::text::shape_common::{emit_decoration_rect, glyphs_of_run, DecorationRect};
use agalma::font::{FontFamilyEntry, FontStyle};
use agalma::palette::{Palette, ThemeColor};
use agalma::text::FontRequest;

// ─── Draw ───────────────────────────────────────────────────────────────────

/// The run-local → device-px transform [`draw_rich_text`] places
/// `run` with, for hosts that retain the run (see
/// [`SceneBuilder::record_rich_label`]) and need to hit-test or paint
/// a cursor against the very layout on screen. Call it after the
/// run's final `set_max_width`, with the same arguments the draw uses.
pub fn rich_text_to_device(
    run: &RichTextRun,
    x: f64,
    y: f64,
    anchor: RichAnchor,
    transform: Affine,
) -> Affine {
    let offsets = run.layout_bounds().resolve(anchor);
    Affine::translate((x, y))
        * transform
        * Affine::translate((-offsets.ref_x as f64, -offsets.ref_y as f64))
}

#[allow(clippy::too_many_arguments)]
pub fn draw_rich_text(
    scene: &mut dyn SceneBuilder,
    run: &RichTextRun,
    x: f64,
    y: f64,
    anchor: RichAnchor,
    transform: Affine,
    pick_id: PickId,
) {
    let bounds = run.layout_bounds();
    let offsets = bounds.resolve(anchor);
    let final_transform = Affine::translate((x, y)) * transform;

    // Block backgrounds + borders first — the unfiltered ones. A
    // filtered block's paint waits for its glyphs: the two draw as one
    // unit inside the block's filter layer.
    let dpi = run.dpi;
    let base_spec = crate::text::shape_common::font_spec_of(&run.base_style);
    let group = run.group.for_placement(x, y, transform);
    let blocks = run.blocks.borrow();
    let paints = run.block_paints();
    let groups = block_filter_groups(run, &blocks, &paints);
    for paint in &paints {
        // A paint inside a filtered block draws in its group's layer;
        // only group-free paints draw here.
        if paint_owner(&groups, paint).is_some() {
            continue;
        }
        emit_block_paint(scene, paint, offsets, final_transform, dpi, pick_id);
    }
    let ctx = RichDrawCtx {
        offsets,
        final_transform,
        pick_id,
        dpi,
        base_spec: &base_spec,
        group,
    };
    emit_block_range(
        scene,
        run,
        &blocks,
        &paints,
        &groups,
        0,
        blocks.len(),
        ctx,
        &[],
    );
}

/// Everything `draw_rich_text` threads through to the per-block
/// emission, bundled so the recursive group walk stays readable.
#[derive(Clone, Copy)]
struct RichDrawCtx<'a> {
    offsets: super::anchor::AnchorOffsets,
    final_transform: Affine,
    pick_id: PickId,
    dpi: f64,
    base_spec: &'a crate::text::FontRequest,
    group: crate::scene::TextGroup,
}

/// A block-level filter's span of coverage: the leaf blocks it wraps
/// (its own paint, markers and glyphs included), the effect, and the
/// run-local bounds the layer's clip inflates from.
struct BlockFilterGroup<'a> {
    range: (usize, usize),
    filter: &'a agalma::filter::Filter,
    bounds: crate::geometry::Rect,
    /// A leaf's own group, as opposed to a container's. A leaf group
    /// wraps only that leaf's paint, markers and glyphs, so where a
    /// container and its single leaf cover the same range the
    /// container's layer is the outer one.
    is_leaf: bool,
}

/// `outer` covers `inner` — the group-containment test on leaf ranges.
fn covers(outer: (usize, usize), inner: (usize, usize)) -> bool {
    outer.0 <= inner.0 && inner.1 <= outer.1
}

/// The group a paint draws in. A leaf's own box belongs to that leaf's
/// group when it has one; otherwise — and always for a container's box,
/// which sits outside any leaf — to the innermost container group
/// covering its leaves.
fn paint_owner<'g>(
    groups: &'g [BlockFilterGroup<'g>],
    paint: &super::block::BlockPaint,
) -> Option<&'g BlockFilterGroup<'g>> {
    if paint.is_leaf {
        if let Some(own) = groups
            .iter()
            .find(|g| g.is_leaf && g.range == paint.leaf_range)
        {
            return Some(own);
        }
    }
    groups
        .iter()
        .filter(|g| !g.is_leaf && covers(g.range, paint.leaf_range))
        .min_by_key(|g| g.range.1 - g.range.0)
}

/// The filtered blocks of a run: every container whose style carries a
/// filter spans the leaf blocks it contains, every filtered leaf spans
/// itself. Containers come first so that, where a container and a leaf
/// cover the same single block, the container's layer wraps the leaf's.
fn block_filter_groups<'a>(
    run: &'a RichTextRun,
    blocks: &'a [BlockLayout],
    paints: &[super::block::BlockPaint],
) -> Vec<BlockFilterGroup<'a>> {
    // The clip base for a span of leaves: the blocks' own outer rects,
    // unioned with any paint boxes covering them.
    let bounds_of = |range: (usize, usize)| {
        let mut bounds: Option<crate::geometry::Rect> = None;
        let mut grow = |r: crate::geometry::Rect| {
            bounds = Some(match bounds {
                Some(b) => b.union(r),
                None => r,
            });
        };
        for bl in &blocks[range.0..=range.1] {
            grow(bl.outer_rect());
        }
        for paint in paints {
            if covers(range, paint.leaf_range) {
                grow(paint.outer_rect);
            }
        }
        bounds.unwrap_or(crate::geometry::Rect::ZERO)
    };
    let mut groups = Vec::new();
    for container in &run.containers {
        let Some(filter) = container.style.filter.as_ref() else {
            continue;
        };
        let leaves: Vec<usize> = blocks
            .iter()
            .enumerate()
            .filter(|(_, bl)| {
                bl.text_range.start >= container.range.start
                    && bl.text_range.end <= container.range.end
            })
            .map(|(i, _)| i)
            .collect();
        let Some((&first, &last)) = leaves.first().zip(leaves.last()) else {
            continue;
        };
        let range = (first, last);
        groups.push(BlockFilterGroup {
            range,
            filter,
            bounds: bounds_of(range),
            is_leaf: false,
        });
    }
    for (i, bl) in blocks.iter().enumerate() {
        let Some(filter) = bl.style.filter.as_ref() else {
            continue;
        };
        groups.push(BlockFilterGroup {
            range: (i, i),
            filter,
            bounds: bounds_of((i, i)),
            is_leaf: true,
        });
    }
    groups
}

/// Emit leaf blocks `lo..hi`, wrapping each filtered block's paint,
/// markers and glyphs in one filter layer. Unfiltered paints nested
/// inside a group draw in the group's recording, ahead of its glyphs.
///
/// `open` holds the groups already wrapping this call, outermost
/// first. Only a group that is not yet open and lies inside `lo..hi`
/// opens a new layer, so a container and a leaf sharing one range nest
/// once instead of wrapping each other without end.
#[allow(clippy::too_many_arguments)]
fn emit_block_range(
    scene: &mut dyn SceneBuilder,
    run: &RichTextRun,
    blocks: &[BlockLayout],
    paints: &[super::block::BlockPaint],
    groups: &[BlockFilterGroup],
    lo: usize,
    hi: usize,
    ctx: RichDrawCtx,
    open: &[usize],
) {
    let palette = &run.palette;
    let mut i = lo;
    while i < hi {
        // Outermost first: the widest group starting here, a container
        // ahead of a leaf on the same range.
        let found = groups
            .iter()
            .enumerate()
            .filter(|(index, g)| g.range.0 == i && g.range.1 < hi && !open.contains(index))
            .min_by_key(|(_, g)| (std::cmp::Reverse(g.range.1 - g.range.0), g.is_leaf));
        let Some((group_index, group)) = found else {
            emit_block_contents(scene, run, &blocks[i], palette, ctx);
            i += 1;
            continue;
        };
        // The group's whole content — its paint, any nested unfiltered
        // paints, markers and glyphs — records once and replays inside
        // the filter's layer, so the effect takes the block as a unit.
        let mut recording = GroupRecording::default();
        for paint in paints {
            // Only the paints this group owns draw here — a nested
            // group's wait for that group's layer, and a paint no
            // group owns has already drawn unfiltered.
            let Some(owner) = paint_owner(groups, paint) else {
                continue;
            };
            if !std::ptr::eq(owner, group) {
                continue;
            }
            super::border::emit_block_paint_plain(
                &mut recording,
                paint,
                ctx.offsets,
                ctx.final_transform,
                ctx.dpi,
                ctx.pick_id,
            );
        }
        let mut nested_open = open.to_vec();
        nested_open.push(group_index);
        emit_block_range(
            &mut recording,
            run,
            blocks,
            paints,
            groups,
            group.range.0,
            group.range.1 + 1,
            ctx,
            &nested_open,
        );
        match crate::filter::resolve_filter(
            group.filter,
            palette,
            agalma::length::LengthAnchors::DEFAULT,
            ctx.dpi,
        ) {
            Ok(resolved) => {
                let clip_rect = crate::geometry::Rect::new(
                    group.bounds.x0 - ctx.offsets.ref_x as f64,
                    group.bounds.y0 - ctx.offsets.ref_y as f64,
                    group.bounds.x1 - ctx.offsets.ref_x as f64,
                    group.bounds.y1 - ctx.offsets.ref_y as f64,
                );
                let clip = crate::filter::filter_clip(&resolved, clip_rect);
                let clip = crate::geometry::Shape::to_path(&clip, 0.0);
                scene.push_filter_layer(resolved, ctx.final_transform, &clip);
                recording.replay(scene);
                scene.pop_layer();
            }
            Err(unsupported) => {
                scene.warn(crate::scene::SceneWarning::UnsupportedFilter {
                    name: unsupported.kind,
                });
                recording.replay(scene);
            }
        }
        i = group.range.1 + 1;
    }
}

/// A filtered group's recording, plus the warnings raised while it was
/// drawn. A plain recording drops warnings, since a backend's own
/// degradations only surface on replay; the ones the rich-text draw
/// raises itself (an unresolvable span or block filter) would be lost,
/// so they are held here and forwarded with the replay.
#[derive(Default)]
pub(super) struct GroupRecording {
    ops: crate::scene::recording::RecordingScene,
    warnings: Vec<crate::scene::SceneWarning>,
}

impl GroupRecording {
    /// The warnings raised while recording, in order.
    #[cfg(test)]
    pub(super) fn warnings(&self) -> &[crate::scene::SceneWarning] {
        &self.warnings
    }

    /// Replay the recorded draws into `scene`, then its warnings.
    fn replay(&self, scene: &mut dyn SceneBuilder) {
        self.ops.replay(scene);
        for warning in &self.warnings {
            scene.warn(*warning);
        }
    }
}

impl SceneBuilder for GroupRecording {
    fn clear(&mut self) {
        self.ops.clear();
        self.warnings.clear();
    }

    fn fill(
        &mut self,
        rule: crate::path::FillRule,
        transform: Affine,
        brush: &Brush,
        brush_transform: Option<Affine>,
        path: &crate::path::Path,
        pick_id: PickId,
    ) {
        self.ops
            .fill(rule, transform, brush, brush_transform, path, pick_id);
    }

    fn record_rich_label(&mut self, run: &std::rc::Rc<RichTextRun>, to_device: Affine) {
        self.ops.record_rich_label(run, to_device);
    }

    fn stroke(
        &mut self,
        stroke: &crate::stroke::Stroke,
        transform: Affine,
        brush: &Brush,
        brush_transform: Option<Affine>,
        path: &crate::path::Path,
        pick_id: PickId,
    ) {
        self.ops
            .stroke(stroke, transform, brush, brush_transform, path, pick_id);
    }

    fn draw_image(
        &mut self,
        image: &crate::brush::Image,
        transform: Affine,
        sampling: crate::brush::Sampling,
        alpha: f32,
        pick_id: PickId,
    ) {
        self.ops
            .draw_image(image, transform, sampling, alpha, pick_id);
    }

    fn draw_glyphs(&mut self, run: &GlyphRun<'_>, pick_id: PickId) {
        self.ops.draw_glyphs(run, pick_id);
    }

    fn draw_mesh(&mut self, mesh: &crate::mesh::Mesh, transform: Affine, pick_id: PickId) {
        self.ops.draw_mesh(mesh, transform, pick_id);
    }

    fn push_layer(
        &mut self,
        blend: crate::blend::BlendMode,
        alpha: f32,
        transform: Affine,
        clip: &crate::path::Path,
    ) {
        self.ops.push_layer(blend, alpha, transform, clip);
    }

    fn push_filter_layer(
        &mut self,
        filter: crate::filter::Filter,
        transform: Affine,
        clip: &crate::path::Path,
    ) {
        self.ops.push_filter_layer(filter, transform, clip);
    }

    fn pop_layer(&mut self) {
        self.ops.pop_layer();
    }

    fn warn(&mut self, warning: crate::scene::SceneWarning) {
        self.warnings.push(warning);
    }

    fn push_pick_scope(&mut self, scope: &crate::pick::PickScope) {
        self.ops.push_pick_scope(scope);
    }

    fn pop_pick_scope(&mut self) {
        self.ops.pop_pick_scope();
    }
}

/// One leaf block's markers and glyph lines — the body
/// [`draw_rich_text`] runs per block, extracted so filtered blocks can
/// record it for replay inside their filter layer.
fn emit_block_contents(
    scene: &mut dyn SceneBuilder,
    run: &RichTextRun,
    bl: &BlockLayout,
    palette: &Palette,
    ctx: RichDrawCtx,
) {
    let (offsets, final_transform, pick_id, dpi) =
        (ctx.offsets, ctx.final_transform, ctx.pick_id, ctx.dpi);
    let base_spec = ctx.base_spec;
    let group = ctx.group;
    let block_x = bl.left_px;
    let block_y = bl.y_px;
    emit_marker(
        scene,
        bl,
        palette,
        run.base_brush,
        offsets,
        final_transform,
        dpi,
        pick_id,
        base_spec,
        group,
    );
    if let Some(cont_layout) = &bl.continuation_layout {
        if let Some(first_line) = bl.layout.lines().next() {
            emit_line_glyphs(
                scene,
                first_line,
                block_x,
                block_y,
                bl.first_line_shift_px,
                bl.is_rtl,
                &bl.baseline_shifts,
                &bl.source_inlines,
                &bl.objects,
                palette,
                bl.brush,
                run.base_color.as_ref(),
                bl.glyph_backdrop(palette),
                dpi,
                offsets,
                final_transform,
                pick_id,
                SourceCtx {
                    text: &bl.source_text,
                    base: base_spec,
                    group,
                    links: &bl.source_links,
                },
            );
        }
        let cont_y = block_y + bl.first_line_height_px;
        for line in cont_layout.lines() {
            emit_line_glyphs(
                scene,
                line,
                block_x,
                cont_y,
                bl.continuation_shift_px,
                bl.is_rtl,
                &bl.continuation_baseline_shifts,
                &bl.continuation_inlines,
                &bl.continuation_objects,
                palette,
                bl.brush,
                run.base_color.as_ref(),
                bl.glyph_backdrop(palette),
                dpi,
                offsets,
                final_transform,
                pick_id,
                SourceCtx {
                    text: &bl.continuation_text,
                    base: base_spec,
                    group,
                    links: &bl.continuation_links,
                },
            );
        }
    } else {
        for (line_index, line) in bl.layout.lines().enumerate() {
            let per_line_shift = if line_index == 0 {
                bl.first_line_shift_px
            } else {
                bl.continuation_shift_px
            };
            emit_line_glyphs(
                scene,
                line,
                block_x,
                block_y,
                per_line_shift,
                bl.is_rtl,
                &bl.baseline_shifts,
                &bl.source_inlines,
                &bl.objects,
                palette,
                bl.brush,
                run.base_color.as_ref(),
                bl.glyph_backdrop(palette),
                dpi,
                offsets,
                final_transform,
                pick_id,
                SourceCtx {
                    text: &bl.source_text,
                    base: base_spec,
                    group,
                    links: &bl.source_links,
                },
            );
        }
    }
}

/// Emit one parley line's glyph runs (with span backgrounds,
/// per-span or outer outlines, and decorations) into `scene`.
/// Extracted so [`draw_rich_text`] can call it twice for the
/// asymmetric-shift case (first line + continuation lines).
///
/// `is_rtl` controls how `shift_px` is applied: under Ltr it pushes
/// the glyph run rightward from the block's left edge (indent gutter
/// on the left); under Rtl the shift is not added — the block's
/// Describe how a resolved span asked for its face.
///
/// `ResolvedStyle` names at most one family; where it names none the
/// block's base chain applies, which is the same fallback the shaper
/// used when it picked the face.
fn font_spec_of_resolved(style: &ResolvedStyle, base: &FontRequest) -> FontRequest {
    FontRequest {
        families: match &style.family {
            Some(name) => vec![FontFamilyEntry::Named(name.clone())],
            None => base.families.clone(),
        },
        weight: style.weight,
        style: if style.italic {
            FontStyle::Italic
        } else {
            FontStyle::Normal
        },
        width: style.width,
        tracking: style.tracking,
        size_pt: style.size_pt as f32,
        features: style.features.clone(),
        variations: base.variations.clone(),
    }
}

/// What a line's glyph runs need in order to say where they came from.
///
/// Bundled because `emit_line_glyphs` already carries a long parameter
/// list and these three always travel together.
#[derive(Clone, Copy)]
pub(crate) struct SourceCtx<'a> {
    /// The text this line's layout was shaped from. Byte ranges a glyph
    /// run reports index into it.
    pub text: &'a str,
    /// The block's base font description, used where a run falls
    /// outside every styled span.
    pub base: &'a FontRequest,
    /// The block this line belongs to.
    pub group: TextGroup,
    /// Link destinations over `text`.
    pub links: &'a [LinkRun],
}

/// narrower shape width plus parley's right-alignment already leaves
/// the indent gutter on the right side of the block.
#[allow(clippy::too_many_arguments)]
fn emit_line_glyphs(
    scene: &mut dyn SceneBuilder,
    line: parley::layout::Line<'_, RichBrush>,
    block_x: f32,
    block_y: f32,
    shift_px: f32,
    is_rtl: bool,
    baseline_shifts: &[BaselineRun],
    inlines: &[InlineRun],
    objects: &[ObjectLayout],
    palette: &Palette,
    base_brush: Color,
    base_color: Option<&ThemeColor>,
    backdrop: Color,
    dpi: f64,
    offsets: super::anchor::AnchorOffsets,
    final_transform: Affine,
    pick_id: PickId,
    src: SourceCtx<'_>,
) {
    // First pass — record positions of any InlineBoxes on this line
    // so we can bracket span paint rects with the reserved padding
    // space. Keyed by id (assigned at shape time: 2*i = left,
    // 2*i + 1 = right), and images from `OBJECT_ID_BASE` up, which is
    // what tells the two kinds apart here.
    let mut inline_box_x: std::collections::HashMap<u64, (f32, f32)> =
        std::collections::HashMap::new();
    let effective_shift = if is_rtl { 0.0 } else { shift_px };
    let x_base = block_x + effective_shift - offsets.ref_x;
    for item in line.items() {
        if let PositionedLayoutItem::InlineBox(ib) = item {
            if let Some(object) = object_for_box(objects, ib.id) {
                // Images paint under the glyphs of their own line, so
                // text that overlaps one stays legible.
                let rect = crate::geometry::Rect::new(
                    f64::from(ib.x + x_base),
                    f64::from(block_y + ib.y + object.dy_px - offsets.ref_y),
                    f64::from(ib.x + x_base + ib.width),
                    f64::from(block_y + ib.y + object.dy_px + ib.height - offsets.ref_y),
                );
                emit_object(scene, object, rect, final_transform, pick_id);
                continue;
            }
            inline_box_x.insert(ib.id, (ib.x, ib.x + ib.width));
        }
    }
    let mut cursor = crate::text::shape_common::GlyphRunCursor::default();
    for item in line.items() {
        let PositionedLayoutItem::GlyphRun(gr) = item else {
            cursor.skip_item();
            continue;
        };
        let prun = gr.run();
        let font = Font::from_data(prun.font().clone());
        let brush_color = gr.style().brush.0;
        let brush = Brush::Solid(brush_color);
        let run_range = prun.text_range();
        let font_size = prun.font_size();
        let dy_px = pt_to_px(baseline_shift_for_range(baseline_shifts, &run_range), dpi);
        let metrics = prun.metrics();
        let baseline = gr.baseline();
        // Under Rtl the shape width was narrowed by `shift_px` and
        // parley right-aligns into it, so the indent gutter already
        // sits on the right of the block — no positional shift needed.
        let run_x_base = x_base;
        let glyph_x0 = run_x_base + gr.offset();
        let glyph_x1 = glyph_x0 + gr.advance();
        let y_base = block_y + baseline - offsets.ref_y - dy_px;

        // ── Match GlyphRun to InlineRun. Parley's `Run::text_range`
        //    reports the **parent** run's byte range (which spans
        //    every GlyphRun in the line, since a style-driven split
        //    subdivides one Run into multiple GlyphRuns without
        //    changing its logical extent). To identify which
        //    InlineRun owns this specific GlyphRun we match on the
        //    resolved brush colour: parley splits GlyphRuns on
        //    `Brush` changes, and each InlineRun's `delta.color`
        //    (or the block's `base_brush` fallback) determines that
        //    brush. When two InlineRuns resolve to the same colour
        //    (a background-only or text_stroke-only span with no
        //    `color`) parley cannot distinguish them at all — the
        //    span's decorations are not observable and, correctly,
        //    the outline pass doesn't fire. Callers wanting an
        //    outlined span therefore set `color` alongside
        //    `text_stroke` (or fold both into a sheet entry).
        let gr_brush = gr.style().brush.0;
        // Prefer a decorated InlineRun (has bg / border / text_stroke)
        // whose resolved colour matches this GlyphRun's brush — those
        // are the InlineRuns whose decorations we can actually emit.
        // Falls back to any overlapping InlineRun with matching brush
        // so plain (colour-only) spans still resolve for the fill pass.
        // The innermost color behind a span's glyphs: its own chip
        // background, or the block's backdrop — the same resolution
        // the shape pass used, so the brush comparison below agrees
        // with the brush parley baked into the GlyphRun.
        let span_backdrop = |r: &InlineRun| -> Color {
            r.style
                .background
                .as_ref()
                .map_or(backdrop, |bg| bg.resolve_against(palette, backdrop))
        };
        let brush_matches = |r: &&InlineRun| -> bool {
            let overlaps = r.range.start < run_range.end && r.range.end > run_range.start;
            if !overlaps {
                return false;
            }
            // Mirror of the shape pass: an unset color inherits the
            // block brush, re-resolved against the span's own chip.
            let inherited = match (base_color, &r.style.background) {
                (Some(tc), Some(_)) => tc.resolve_against(palette, span_backdrop(r)),
                _ => base_brush,
            };
            let effective = r
                .style
                .color
                .as_ref()
                .map(|c| c.resolve_against(palette, span_backdrop(r)))
                .unwrap_or(inherited);
            effective == gr_brush
        };
        let has_decoration = |r: &&InlineRun| -> bool {
            r.style.background.is_some()
                || (r.style.border_color.is_some()
                    && r.style.border_width_pt.iter().any(|w| *w > 0.0))
                || (r.style.text_stroke.is_some() && r.style.text_stroke_width_pt > 0.0)
                || r.style.filter.is_some()
        };
        let matched: Option<&InlineRun> = inlines
            .iter()
            .find(|r| brush_matches(r) && has_decoration(r))
            .or_else(|| inlines.iter().find(brush_matches));

        // A span-level filter wraps the whole line-fragment —
        // background, border, outline, glyphs and decorations — in one
        // filter layer, clipped to the fragment's paint rect inflated
        // by the effect's reach. `.censored` (a blur) and `.emph` (a
        // glow) are the canonical classes. The layer opens before the
        // fragment's background/border emission and closes after its
        // decorations, at the end of this loop body.
        let span_filter = matched.and_then(|inl| inl.style.filter.as_ref()).map(|f| {
            crate::filter::resolve_filter(f, palette, agalma::length::LengthAnchors::DEFAULT, dpi)
        });
        let mut opened_filter = false;
        if let Some(inl) = matched {
            match &span_filter {
                Some(Ok(filter)) => {
                    let idx = inlines.iter().position(|r| std::ptr::eq(r, inl));
                    let left_box_x =
                        idx.and_then(|i| inline_box_x.get(&((i as u64) * 2)).map(|(x0, _)| *x0));
                    let right_box_x1 = idx
                        .and_then(|i| inline_box_x.get(&((i as u64) * 2 + 1)).map(|(_, x1)| *x1));
                    let starts_here = inl.range.start >= run_range.start;
                    let ends_here = inl.range.end <= run_range.end;
                    let x0 = if starts_here {
                        left_box_x.map(|x| x + run_x_base).unwrap_or(glyph_x0)
                    } else {
                        glyph_x0
                    };
                    let x1 = if ends_here {
                        right_box_x1.map(|x| x + run_x_base).unwrap_or(glyph_x1)
                    } else {
                        glyph_x1
                    };
                    let rect = crate::geometry::Rect::new(
                        x0 as f64,
                        (y_base - metrics.ascent) as f64,
                        x1 as f64,
                        (y_base + metrics.descent) as f64,
                    );
                    let clip = crate::filter::filter_clip(filter, rect);
                    let clip = crate::geometry::Shape::to_path(&clip, 0.0);
                    scene.push_filter_layer(*filter, final_transform, &clip);
                    opened_filter = true;
                }
                Some(Err(unsupported)) => {
                    scene.warn(crate::scene::SceneWarning::UnsupportedFilter {
                        name: unsupported.kind,
                    });
                }
                None => {}
            }
        }

        // ── Span background + border, per line-fragment. Bracketed
        //    by any InlineBox padding placeholders on this line.
        if let Some(inl) = matched {
            let d = &inl.style;
            let has_bg = d.background.is_some();
            let has_border = d.border_color.is_some() && d.border_width_pt.iter().any(|w| *w > 0.0);
            if has_bg || has_border {
                let idx = inlines.iter().position(|r| std::ptr::eq(r, inl));
                let left_box_x =
                    idx.and_then(|i| inline_box_x.get(&((i as u64) * 2)).map(|(x0, _)| *x0));
                let right_box_x1 =
                    idx.and_then(|i| inline_box_x.get(&((i as u64) * 2 + 1)).map(|(_, x1)| *x1));
                let starts_here = inl.range.start >= run_range.start;
                let ends_here = inl.range.end <= run_range.end;
                // Rect x: extend to include the InlineBox padding
                // space when it's on this line-fragment.
                // InlineBox positions come from parley in the same
                // layout frame as `gr.offset()` / `gr.advance()`, so
                // to get screen coords we apply the same translation
                // (`block_x + shift_px - offsets.ref_x`) as the glyph
                // positions.
                let x0_paint = if starts_here {
                    left_box_x.map(|x| x + run_x_base).unwrap_or(glyph_x0)
                } else {
                    glyph_x0
                };
                let x1_paint = if ends_here {
                    right_box_x1.map(|x| x + run_x_base).unwrap_or(glyph_x1)
                } else {
                    glyph_x1
                };
                // Vertical: inflate by padding.top / .bottom. Font
                // ascent / descent give the natural line extent.
                let t_pad = (d.padding_pt[0] * dpi / 72.0) as f32;
                let b_pad = (d.padding_pt[2] * dpi / 72.0) as f32;
                let y0_paint = y_base - metrics.ascent - t_pad;
                let y1_paint = y_base + metrics.descent + b_pad;
                if x1_paint > x0_paint && y1_paint > y0_paint {
                    let rect = crate::geometry::Rect::new(
                        x0_paint as f64,
                        y0_paint as f64,
                        x1_paint as f64,
                        y1_paint as f64,
                    );
                    let corner_radius = (d.border_radius_pt * dpi / 72.0) as f32;
                    let path = if corner_radius > 0.0 {
                        crate::primitives::rounded_rect(rect, corner_radius as f64)
                    } else {
                        crate::primitives::rect(rect)
                    };
                    if let Some(bg) = &d.background {
                        let c = bg.resolve_against(palette, backdrop);
                        scene.fill(
                            crate::path::FillRule::NonZero,
                            final_transform,
                            &Brush::Solid(c),
                            None,
                            &path,
                            pick_id,
                        );
                    }
                    if let Some(bc) = &d.border_color {
                        let [t, r, b, l] = d.border_width_pt;
                        let uniform =
                            ((t - r).abs() < 1e-3 && (r - b).abs() < 1e-3 && (b - l).abs() < 1e-3)
                                .then_some(t);
                        // Only handle uniform-width borders on inline
                        // spans; per-side is a rare case for inline.
                        if let Some(w_pt) = uniform {
                            let w_px = (w_pt * dpi / 72.0) as f32;
                            if w_px > 0.0 {
                                let c = bc.resolve(palette);
                                let stroke = crate::stroke::Stroke::new(w_px as f64)
                                    .with_caps(crate::stroke::Cap::Butt)
                                    .with_join(crate::stroke::Join::Miter);
                                scene.stroke(
                                    &stroke,
                                    final_transform,
                                    &Brush::Solid(c),
                                    None,
                                    &path,
                                    pick_id,
                                );
                            }
                        }
                    }
                }
            }
        }

        let glyphs = glyphs_of_run(&gr, run_x_base, block_y - offsets.ref_y - dy_px);
        if glyphs.is_empty() {
            continue;
        }

        // Where this run's characters live. Attribution to an
        // `InlineRun` above matches on resolved colour, which cannot
        // separate two spans that resolve alike; the byte range can, so
        // the font description a run reports is taken from whichever
        // span actually contains it.
        let glyph_start = cursor.advance(&gr, glyphs.len());
        let span = crate::text::shape_common::text_range_of_run(&gr, glyph_start, glyphs.len());
        let owning_style = span.as_ref().and_then(|r| {
            inlines
                .iter()
                .find(|inl| inl.range.start <= r.start && inl.range.end >= r.end)
                .or_else(|| {
                    inlines
                        .iter()
                        .find(|inl| inl.range.start < r.end && inl.range.end > r.start)
                })
                .map(|inl| &inl.style)
        });
        let run_spec = owning_style.map(|st| font_spec_of_resolved(st, src.base));
        let source = span.as_ref().map(|r| TextSource {
            text: src.text.get(r.clone()).unwrap_or(""),
            font: run_spec.as_ref().unwrap_or(src.base),
            advance: gr.advance(),
            rtl: prun.is_rtl(),
            decorations: Decorations {
                underline: gr.style().underline.as_ref().map(|d| Rule {
                    thickness: d.size.unwrap_or(metrics.underline_size).max(0.0),
                    offset: d.offset.unwrap_or(metrics.underline_offset),
                }),
                strikethrough: gr.style().strikethrough.as_ref().map(|d| Rule {
                    thickness: d.size.unwrap_or(metrics.strikethrough_size).max(0.0),
                    offset: d.offset.unwrap_or(metrics.strikethrough_offset),
                }),
            },
            link: span
                .as_ref()
                .and_then(|r| {
                    src.links
                        .iter()
                        .find(|l| l.range.start < r.end && l.range.end > r.start)
                })
                .map(|l| l.dest.as_str()),
            group: src.group,
        });

        // ── Outline pass (behind fill). Sourced from
        //    `text_stroke` on any matching InlineRun —
        //    typically set on a specific span class (e.g. a
        //    `.haloed` custom class) so a caller who wants a
        //    document-wide outline just sets the field on the
        //    sheet's root `paragraph` / `heading` classes.
        let span_outline_owned: Option<(Brush, crate::stroke::Stroke)> = matched.and_then(|inl| {
            let color = inl.style.text_stroke.as_ref()?;
            let w_px = (inl.style.text_stroke_width_pt * dpi / 72.0) as f32;
            if w_px <= 0.0 {
                return None;
            }
            Some((
                Brush::Solid(color.resolve_against(palette, span_backdrop(inl))),
                crate::stroke::Stroke::new(w_px as f64),
            ))
        });
        if let Some((ob, os)) = span_outline_owned.as_ref() {
            let outline_run = GlyphRun {
                font: &font,
                font_size,
                transform: final_transform,
                glyph_transform: None,
                brush: ob,
                brush_alpha: 1.0,
                hint: false,
                glyphs: &glyphs,
                normalized_coords: prun.normalized_coords(),
                style: Some(os),
                // Decorations belong to the fill pass below, which
                // draws them; repeating them here would double the rule.
                source: source.map(|s| TextSource {
                    decorations: Decorations::default(),
                    ..s
                }),
            };
            // The fill pass owns picking; the halo behind it must not
            // widen the hit area.
            scene.draw_glyphs(&outline_run, PickId::Skip);
        }

        // Fill pass.
        let glyph_run = GlyphRun {
            font: &font,
            font_size,
            transform: final_transform,
            glyph_transform: None,
            brush: &brush,
            brush_alpha: 1.0,
            hint: false,
            glyphs: &glyphs,
            normalized_coords: prun.normalized_coords(),
            style: None,
            source,
        };
        scene.draw_glyphs(&glyph_run, pick_id);

        // Decorations (over glyphs).
        let style = gr.style();
        if style.underline.is_some() || style.strikethrough.is_some() {
            if let Some(deco) = &style.underline {
                emit_decoration_rect(
                    scene,
                    DecorationRect {
                        x0: glyph_x0,
                        x1: glyph_x1,
                        top: y_base - deco.offset.unwrap_or(metrics.underline_offset),
                        thickness: deco.size.unwrap_or(metrics.underline_size).max(0.0),
                    },
                    &brush,
                    final_transform,
                    pick_id,
                );
            }
            if let Some(deco) = &style.strikethrough {
                emit_decoration_rect(
                    scene,
                    DecorationRect {
                        x0: glyph_x0,
                        x1: glyph_x1,
                        top: y_base - deco.offset.unwrap_or(metrics.strikethrough_offset),
                        thickness: deco.size.unwrap_or(metrics.strikethrough_size).max(0.0),
                    },
                    &brush,
                    final_transform,
                    pick_id,
                );
            }
        }
        if opened_filter {
            scene.pop_layer();
        }
    }
}
/// Horizontal extent (px) a block's marker occupies, in run-local
/// coordinates. The marker sits in the list's start gutter, so under
/// Rtl it hangs off the block's right edge instead of its left.
pub(crate) fn marker_x_range(bl: &BlockLayout, marker: &MarkerLayout) -> (f32, f32) {
    if bl.is_rtl {
        let x0 = bl.left_px + bl.shape_width_px + marker.gap_px;
        (x0, x0 + marker.width_px)
    } else {
        let x1 = bl.left_px - marker.gap_px;
        (x1 - marker.width_px, x1)
    }
}

/// Draw a block's list-item marker, right-aligned into the gutter on
/// the start side and sharing the first line's baseline.
#[allow(clippy::too_many_arguments)]
fn emit_marker(
    scene: &mut dyn SceneBuilder,
    bl: &BlockLayout,
    palette: &Palette,
    base_brush: Color,
    offsets: super::anchor::AnchorOffsets,
    final_transform: Affine,
    dpi: f64,
    pick_id: PickId,
    base_spec: &FontRequest,
    group: TextGroup,
) {
    let Some(marker) = &bl.marker else { return };
    let Some(body_line) = bl.layout.lines().next() else {
        return;
    };
    let Some(marker_line) = marker.layout.lines().next() else {
        return;
    };
    let (x0, _) = marker_x_range(bl, marker);
    // Align the marker's baseline with the item's first line so a
    // bullet and its text sit on the same rule.
    let dy = bl.y_px + body_line.metrics().baseline - marker_line.metrics().baseline;
    for line in marker.layout.lines() {
        emit_line_glyphs(
            scene,
            line,
            x0,
            dy,
            0.0,
            false,
            &[],
            &[],
            &[],
            palette,
            base_brush,
            None,
            bl.glyph_backdrop(palette),
            dpi,
            offsets,
            final_transform,
            pick_id,
            SourceCtx {
                text: &marker.text,
                base: base_spec,
                group,
                links: &[],
            },
        );
    }
}
/// The accumulated baseline shift (pt) covering `run_range`. Nested
/// shifts are emitted innermost-first, so the first overlap wins.
pub(super) fn baseline_shift_for_range(shifts: &[BaselineRun], run_range: &Range<usize>) -> f64 {
    for bs in shifts {
        if run_range.start < bs.range.end && bs.range.start < run_range.end {
            return bs.shift_pt;
        }
    }
    0.0
}
