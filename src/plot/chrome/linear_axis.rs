//! Shared linear-axis renderer — used by the rectilinear axis (where
//! the baseline lies along a panel edge) and by the polar radius axis
//! (where the baseline is a radial spoke at some angle).
//!
//! A linear axis is fully described by:
//! - a baseline segment in pixel space (`start` → `end`),
//! - a unit vector perpendicular to the baseline indicating which side
//!   tick marks stick out into,
//! - a list of major breaks (frac along the segment, label text), and
//! - an optional list of minor breaks (frac, no labels).
//!
//! Labels sit beyond the tick mark in the tick direction, with their
//! **near edge** at `(tick_end + label_gap_px)`. The same quadrant-
//! aware alignment rules as the rectilinear axis apply, so cardinal
//! tick directions produce centred labels on the perpendicular axis
//! and diagonal directions produce corner alignment.

use crate::brush::Brush;
use crate::color::{rgb, Color};
use crate::geometry::{Affine, Point, Rect};
use crate::pick::PickId;
use crate::plot::chrome::panel::stroke_segment_styled;
use crate::plot::chrome::text::{ChromeRun, RichChrome};
use crate::plot::geom::resolve::build_stroke_for_pattern;
use crate::plot::pick::{item_scope, part_scope, PlotPart};
use crate::plot::theme::{LineElement, RectElement, ResolvedAxis, Theme};
use crate::scene::SceneBuilder;
use crate::stroke::{Cap, Join, Stroke};
use crate::text::TextStyle;

/// Build a kurbo [`Stroke`] from a themed [`LineElement`] at `dpi`,
/// honoring linewidth, linetype (dash pattern), cap, and join.
/// Width is pt, converted to px via the standard `pt * dpi / 72`
/// factor; dash lengths are multiples of that width (see
/// `crate::linetype`). The element cascades over `root` — the
/// theme's root line — before any remaining `None` field falls
/// through to `line_concrete_defaults()`, so a relative width reads
/// against the root width (`anchors.line_width_pt`).
pub(crate) fn stroke_from_line_element(
    el: &LineElement,
    root: &LineElement,
    dpi: f64,
    anchors: crate::plot::theme::LengthAnchors,
) -> Stroke {
    use crate::plot::theme::line_concrete_defaults;
    let defaults = line_concrete_defaults();
    let width_pt = el
        .cascade(root)
        .linewidth_pt
        .or(defaults.linewidth_pt)
        .expect("line linewidth default")
        .resolve(anchors.line_width_pt, anchors);
    let width_px = pt_to_px(width_pt, dpi);
    let cap = el.cap.or(defaults.cap).expect("line cap default");
    let join = el.join.or(defaults.join).expect("line join default");
    let linetype = el
        .linetype
        .clone()
        .or(defaults.linetype)
        .expect("line linetype default");
    build_stroke_for_pattern(width_px, cap, join, &linetype, 0.0, dpi)
}

/// Build a kurbo [`Stroke`] from a themed [`RectElement`]'s border
/// fields — width + linetype. RectElement has no cap/join surface
/// (closed paths don't expose endpoints); the helper picks
/// `Cap::Butt` + `Join::Miter` (the kurbo defaults for closed
/// strokes). Width resolves against the 1.0 pt root linewidth.
pub(crate) fn stroke_from_rect_border(
    el: &RectElement,
    root: &RectElement,
    dpi: f64,
    anchors: crate::plot::theme::LengthAnchors,
) -> Stroke {
    use crate::plot::theme::rect_concrete_defaults;
    let defaults = rect_concrete_defaults();
    let width_pt = el
        .cascade(root)
        .linewidth_pt
        .or(defaults.linewidth_pt)
        .expect("rect linewidth default")
        .resolve(anchors.line_width_pt, anchors);
    let width_px = pt_to_px(width_pt, dpi);
    let linetype = el
        .linetype
        .clone()
        .or(defaults.linetype)
        .expect("rect linetype default");
    build_stroke_for_pattern(width_px, Cap::Butt, Join::Miter, &linetype, 0.0, dpi)
}

// Default measurements are the same constants the theme's concrete
// defaults builders use — so the `Length::Rel(_)` resolution parent
// at chrome time matches what `axis_concrete_defaults` / element
// defaults built into the theme.
pub(crate) use crate::plot::theme::{
    DEFAULT_LINEWIDTH_PT as STROKE_WIDTH_PT, DEFAULT_MINOR_TICK_LENGTH_PT as MINOR_TICK_LENGTH_PT,
    DEFAULT_TICK_GAP_PT as LABEL_GAP_PT, DEFAULT_TICK_LENGTH_PT as TICK_LENGTH_PT,
    DEFAULT_TITLE_GAP_PT as TITLE_GAP_PT,
};
/// Ink for an axis whose text element resolves to `Blank`. Labels
/// aren't drawn in that case, so the brush only has to be well-formed.
fn axis_ink() -> Color {
    rgb(0.0, 0.0, 0.0)
}

pub(crate) fn pt_to_px(pt: f64, dpi: f64) -> f64 {
    pt * dpi / 72.0
}

/// Convert px to pt at the current dpi — the inverse of
/// [`pt_to_px`], for handing a rendered extent to something specified
/// in pt (a `BreakTarget::Spacing`).
pub(crate) fn px_to_pt(px: f64, dpi: f64) -> f64 {
    px * 72.0 / dpi
}

/// Resolved styling for one linear-axis draw call. Carries concrete
/// colors + widths (palette already applied) so the draw routine
/// itself touches no theme types.
pub(crate) struct AxisChromeStyle {
    pub line_brush: Option<Brush>,
    pub line_stroke: Stroke,
    pub line_style: crate::plot::theme::LineStyle,
    pub tick_brush: Option<Brush>,
    pub tick_stroke: Stroke,
    pub tick_style: crate::plot::theme::LineStyle,
    pub minor_brush: Option<Brush>,
    pub minor_stroke: Stroke,
    pub minor_style: crate::plot::theme::LineStyle,
    pub tick_length_px: f64,
    pub minor_tick_length_px: f64,
    pub gap_px: f64,
    /// Gap between the outer edge of the tick-label rail and the
    /// near edge of the axis title, already converted to px.
    pub title_gap_px: f64,
    pub text_style: TextStyle,
    pub text_brush: Brush,
    /// Outline pass for tick labels. `None` draws labels fill-only.
    pub text_outline: Option<crate::plot::chrome::text::TextOutline>,
    /// Markdown context for tick labels. `Some` when the axis's text
    /// element opts in, in which case labels shape through the rich
    /// pipeline and `text_outline` is carried on the sheet instead.
    pub rich: Option<RichChrome>,
    /// The baseline element's filter, with its draw context.
    pub line_filter: Option<crate::plot::chrome::ElementFilterCtx>,
    /// The tick elements' filters, with their draw context.
    pub tick_filter: Option<crate::plot::chrome::ElementFilterCtx>,
    /// The minor-tick element's filter, with its draw context.
    pub minor_tick_filter: Option<crate::plot::chrome::ElementFilterCtx>,
    /// The tick-label element's filter, with its draw context.
    pub text_filter: Option<crate::plot::chrome::ElementFilterCtx>,
    pub draw_labels: bool,
    /// Which side of the baseline the tick-label rail sits on.
    /// `Inside` flips the rail into the panel; tick direction is
    /// unaffected (a negative `tick_length_px` is what points ticks
    /// inward).
    pub label_location: crate::plot::theme::TitleLocation,
}

fn resolve_line_color(el: &LineElement, defaults: &LineElement) -> crate::plot::theme::ThemeColor {
    el.color
        .clone()
        .or_else(|| defaults.color.clone())
        .expect("line color default")
}

impl AxisChromeStyle {
    /// Construct from a `ResolvedAxis` against the theme's palette at
    /// the given dpi. `root_pt` is the parent size relative text sizes
    /// resolve against — see [`crate::plot::chrome::root_text_pt`].
    /// `images` is what a markdown break label resolves image tags
    /// against.
    pub fn from_resolved(
        resolved: &ResolvedAxis,
        theme: &Theme,
        dpi: f64,
        root_pt: f64,
        images: &std::sync::Arc<crate::image_registry::ImageRegistry>,
    ) -> Self {
        use crate::plot::theme::{line_concrete_defaults, text_concrete_defaults};
        let palette = &theme.palette;
        let anchors = crate::plot::theme::LengthAnchors::from_theme(theme);
        let fallback_stroke = || Stroke::new(pt_to_px(STROKE_WIDTH_PT, dpi));
        let mk_brush = |c: Color| Brush::Solid(c);
        let line_defaults = line_concrete_defaults();
        let text_defaults = text_concrete_defaults();

        let line_color = |el: &LineElement| -> Color {
            resolve_line_color(&el.cascade(&theme.line), &line_defaults).resolve(palette)
        };

        let style_of = |el: &LineElement| {
            el.cascade(&theme.line)
                .style
                .or(line_defaults.style)
                .expect("line style default")
        };
        let (line_brush, line_stroke, line_style) = match &resolved.line {
            Some(el) => (
                Some(mk_brush(line_color(el))),
                stroke_from_line_element(el, &theme.line, dpi, anchors),
                style_of(el),
            ),
            None => (
                None,
                fallback_stroke(),
                crate::plot::theme::LineStyle::Single,
            ),
        };
        let (tick_brush, tick_stroke, tick_style) = match &resolved.ticks {
            Some(el) => (
                Some(mk_brush(line_color(el))),
                stroke_from_line_element(el, &theme.line, dpi, anchors),
                style_of(el),
            ),
            None => (
                None,
                fallback_stroke(),
                crate::plot::theme::LineStyle::Single,
            ),
        };
        let (minor_brush, minor_stroke, minor_style) = match &resolved.ticks_minor {
            Some(el) => (
                Some(mk_brush(line_color(el))),
                stroke_from_line_element(el, &theme.line, dpi, anchors),
                style_of(el),
            ),
            None => (
                None,
                fallback_stroke(),
                crate::plot::theme::LineStyle::Single,
            ),
        };

        let (text_style, text_brush, text_outline, rich, draw_labels) = match &resolved.text {
            Some(el) => {
                let color = el
                    .color
                    .clone()
                    .or_else(|| text_defaults.color.clone())
                    .expect("text color default")
                    .resolve(palette);
                (
                    // The whole element, not just its size: family,
                    // weight, width, style, features, variations, line
                    // height, letter spacing and decorations are all
                    // themeable on tick labels.
                    crate::plot::chrome::text::text_style_from(el, root_pt, anchors),
                    mk_brush(color),
                    crate::plot::chrome::text::text_outline_from(el, palette, dpi, anchors),
                    crate::plot::chrome::text::rich_chrome_for(el, theme, dpi, images),
                    true,
                )
            }
            None => (
                TextStyle::new(root_pt as f32),
                mk_brush(axis_ink()),
                None,
                None,
                false,
            ),
        };

        Self {
            line_brush,
            line_stroke,
            line_style,
            tick_brush,
            tick_stroke,
            tick_style,
            minor_brush,
            minor_stroke,
            minor_style,
            tick_length_px: pt_to_px(resolved.tick_length.resolve(TICK_LENGTH_PT, anchors), dpi),
            minor_tick_length_px: pt_to_px(
                resolved
                    .tick_length_minor
                    .resolve(MINOR_TICK_LENGTH_PT, anchors),
                dpi,
            ),
            gap_px: pt_to_px(resolved.tick_gap.resolve(LABEL_GAP_PT, anchors), dpi),
            title_gap_px: pt_to_px(resolved.title_gap.resolve(TITLE_GAP_PT, anchors), dpi),
            text_style,
            text_brush,
            text_outline,
            rich,
            line_filter: crate::plot::chrome::ElementFilterCtx::new(
                resolved
                    .line
                    .as_ref()
                    .map(|el| el.cascade(&theme.line))
                    .as_ref()
                    .and_then(|el| el.filter.as_ref()),
                theme,
                dpi,
            ),
            tick_filter: crate::plot::chrome::ElementFilterCtx::new(
                resolved
                    .ticks
                    .as_ref()
                    .map(|el| el.cascade(&theme.line))
                    .as_ref()
                    .and_then(|el| el.filter.as_ref()),
                theme,
                dpi,
            ),
            minor_tick_filter: crate::plot::chrome::ElementFilterCtx::new(
                resolved
                    .ticks_minor
                    .as_ref()
                    .map(|el| el.cascade(&theme.line))
                    .as_ref()
                    .and_then(|el| el.filter.as_ref()),
                theme,
                dpi,
            ),
            text_filter: crate::plot::chrome::ElementFilterCtx::new(
                resolved.text.as_ref().and_then(|el| el.filter.as_ref()),
                theme,
                dpi,
            ),
            draw_labels,
            label_location: resolved.label_location,
        }
    }
}

/// Draw a linear axis along the segment `start` → `end`. Tick marks
/// stick out in `tick_direction` (a unit vector perpendicular to the
/// segment in screen coordinates).
///
/// Always strokes the baseline segment, even if it visually coincides
/// with a grid line drawn by the surrounding chrome — the axis line
/// is intrinsic to "this is an axis", and cartesian + polar radius
/// axes share that semantics.
///
/// `minors` carries `(break_index, frac)` per minor tick, indexed against
/// the scale's minor-break list the same way [`AxisTick::break_index`] is.
///
/// Pushes a pick scope per piece — line, tick, label — so a hit names which
/// part of the rail it landed on. Every caller gets that: the cartesian axis,
/// the polar radius axis, and both colorbar rails all come through here. The
/// parts are the `Axis*` ones whatever the caller, because it is literally
/// the same rail; the frame *enclosing* this call is what says whether it
/// belongs to an axis or a legend.
/// One major tick on an axis rail.
///
/// `break_index` addresses the scale's own break list, **not** the position
/// of this tick within the drawn set. Nulls and breaks the scale cannot map
/// are dropped on the way here, and an open-ended colorbar trims its first
/// or last tick, so the two differ whenever a scale emits a break that does
/// not survive. Carrying the true index is what lets a consumer recover the
/// domain value as `scale.breaks(..)[break_index]`.
pub(crate) struct AxisTick {
    pub break_index: usize,
    /// Position along the rail, `0..=1`.
    pub frac: f64,
    pub label: String,
}

/// The major ticks a scale contributes to a rail: every break it can map to
/// a finite position, paired with its formatted label.
///
/// The enumeration runs **before** the filters, so a break the scale drops —
/// a [`Value::Null`], or one it cannot map — leaves a gap in the reported
/// indices rather than renumbering everything after it.
pub(crate) fn axis_ticks(
    breaks: &[crate::scales::value::Value],
    scale: &crate::plot::scale::Scale,
) -> Vec<AxisTick> {
    breaks
        .iter()
        .enumerate()
        .filter(|(_, v)| !matches!(v, crate::scales::value::Value::Null))
        .filter_map(|(break_index, v)| {
            scale.map_break(v).as_number().map(|frac| AxisTick {
                break_index,
                frac,
                label: scale.format(v),
            })
        })
        .filter(|t| t.frac.is_finite())
        .collect()
}

/// The minor ticks a scale contributes, as `(break_index, frac)`. Indexed
/// against the scale's minor-break list exactly as [`axis_ticks`] is against
/// its major one.
pub(crate) fn axis_minor_ticks(
    minors: &[crate::scales::value::Value],
    scale: &crate::plot::scale::Scale,
) -> Vec<(usize, f64)> {
    minors
        .iter()
        .enumerate()
        .filter(|(_, v)| !matches!(v, crate::scales::value::Value::Null))
        .filter_map(|(i, v)| scale.map_break(v).as_number().map(|f| (i, f)))
        .filter(|(_, f)| f.is_finite())
        .collect()
}

/// Clearance kept between two surviving labels, px. Added to each
/// label box on all sides, so neighbours land at least
/// `2 * LABEL_PAD_PX` apart.
const LABEL_PAD_PX: f64 = 1.0;

/// One label's ink footprint in screen space, as an oriented box.
/// All labels on a rail share one rotation, so the boxes are directly
/// comparable and a separating-axis test on the box's own two axes is
/// exact — including under rotation, where an axis-aligned bounding
/// box would report false overlaps.
struct LabelBox {
    cx: f64,
    cy: f64,
    hw: f64,
    hh: f64,
    cos: f64,
    sin: f64,
}

impl LabelBox {
    /// True when the two boxes overlap. Assumes both carry the same
    /// rotation — the separating axes are `self`'s.
    fn overlaps(&self, other: &Self) -> bool {
        let dx = other.cx - self.cx;
        let dy = other.cy - self.cy;
        let along = (dx * self.cos + dy * self.sin).abs() <= self.hw + other.hw;
        let across = (dy * self.cos - dx * self.sin).abs() <= self.hh + other.hh;
        along && across
    }
}

/// Coarsest roughly-even subset of `boxes` that fits without overlap,
/// as a keep mask. Terminal labels always survive — they carry the
/// range — even when they overlap each other. Interior labels are
/// admitted by recursive bisection: try the label nearest the spatial
/// midpoint of each gap between kept labels, subdivide the gap only
/// when it lands, and drop the whole gap when it doesn't (squeezing a
/// label in off-centre would crowd one side). `fracs` are the labels'
/// positions along the rail, non-decreasing.
fn bisect_keep(boxes: &[LabelBox], fracs: &[f64]) -> Vec<bool> {
    let n = boxes.len();
    let mut keep = vec![false; n];
    if n == 0 {
        return keep;
    }
    keep[0] = true;
    if n == 1 {
        return keep;
    }
    keep[n - 1] = true;
    let mut stack = vec![(0usize, n - 1)];
    while let Some((lo, hi)) = stack.pop() {
        if hi - lo < 2 {
            continue;
        }
        let mid = (fracs[lo] + fracs[hi]) * 0.5;
        let m = (lo + 1..hi)
            .min_by(|&a, &b| (fracs[a] - mid).abs().total_cmp(&(fracs[b] - mid).abs()))
            .expect("gap of at least two holds an interior index");
        let fits = (0..n)
            .filter(|&i| keep[i])
            .all(|i| !boxes[m].overlaps(&boxes[i]));
        if fits {
            keep[m] = true;
            stack.push((lo, m));
            stack.push((m, hi));
        }
    }
    keep
}

/// Signed standoff of the label rail's anchor from the baseline, px,
/// positive outward along the tick direction. `Outside` labels hold
/// the full tick magnitude off the baseline even when the tick itself
/// grows inward; `Inside` mirrors the rail across the baseline —
/// beyond the inward tick end when the tick points inward, else a
/// bare gap — yielding a negative (inward) standoff. Shared by the
/// draw's [`label_anchor`] and the polar bleed reservation so both
/// place the rail by the same rule.
pub(crate) fn label_rail_standoff_px(style: &AxisChromeStyle) -> f64 {
    match style.label_location {
        crate::plot::theme::TitleLocation::Outside => style.tick_length_px.abs() + style.gap_px,
        crate::plot::theme::TitleLocation::Inside => {
            -((-style.tick_length_px).max(0.0) + style.gap_px)
        }
    }
}

/// Where the label at `pos` sits: the anchor its near edge aligns to,
/// and the direction the label extends into, as a unit vector.
///
/// The side is the one `style.label_location` names: `Outside` puts
/// the rail a tick-length plus gap out from the baseline, on the
/// tick side. `Inside` mirrors that across the baseline: beyond the
/// inward tick end when the tick points inward (negative length),
/// else a gap inside the baseline.
fn label_anchor(
    pos: Point,
    tick_direction: (f64, f64),
    style: &AxisChromeStyle,
) -> (Point, (f64, f64)) {
    let (tx, ty) = tick_direction;
    let standoff = label_rail_standoff_px(style);
    // Unit vector from the baseline toward the label rail. Outside,
    // that is the tick direction; inside, its mirror.
    let sign = match style.label_location {
        crate::plot::theme::TitleLocation::Outside => 1.0,
        crate::plot::theme::TitleLocation::Inside => -1.0,
    };
    let offset = standoff.abs();
    let (dir_x, dir_y) = (sign * tx, sign * ty);
    (
        Point::new(pos.x + offset * dir_x, pos.y + offset * dir_y),
        (dir_x, dir_y),
    )
}

/// Snap a label direction to its alignment quadrant. The dead-band
/// around the cardinals keeps near-vertical / near-horizontal
/// directions from jittering their alignment.
fn snapped_label_dir(direction: (f64, f64)) -> (f64, f64) {
    const CARDINAL_EPS: f64 = 0.05;
    let (tx, ty) = direction;
    let snap = |t: f64| {
        if t > CARDINAL_EPS {
            1.0
        } else if t < -CARDINAL_EPS {
            -1.0
        } else {
            0.0
        }
    };
    (snap(tx), snap(ty))
}

/// Ink box `tick`'s label would occupy, or `None` for a tick outside
/// the rail — it draws nothing and is no obstacle. Anchoring mirrors
/// [`draw_axis_label`]: the box is the shaped run's cap-height band
/// centred the way the draw pass centres it.
fn label_box(
    tick: &AxisTick,
    start: Point,
    end: Point,
    tick_direction: (f64, f64),
    style: &AxisChromeStyle,
    dpi: f64,
) -> Option<LabelBox> {
    if !tick.frac.is_finite() || !(0.0..=1.0).contains(&tick.frac) {
        return None;
    }
    let pos = lerp(start, end, tick.frac);
    let (anchor, direction) = label_anchor(pos, tick_direction, style);
    let run = ChromeRun::shape(&tick.label, &style.text_style, dpi, style.rich.as_ref());
    let w = run.width();
    let cap_h = run.cap_height();
    let (dir_x, dir_y) = snapped_label_dir(direction);
    Some(LabelBox {
        cx: anchor.x + dir_x * w * 0.5,
        cy: anchor.y + dir_y * cap_h * 0.5,
        hw: w * 0.5 + LABEL_PAD_PX,
        hh: cap_h * 0.5 + LABEL_PAD_PX,
        cos: 1.0,
        sin: 0.0,
    })
}

/// Keep mask over `majors`' labels. Ticks outside the rail draw no
/// label and stay `false`; the rest pass through [`bisect_keep`].
fn cull_overlapping_labels(
    majors: &[AxisTick],
    start: Point,
    end: Point,
    tick_direction: (f64, f64),
    style: &AxisChromeStyle,
    dpi: f64,
) -> Vec<bool> {
    let mut idx = Vec::new();
    let mut boxes = Vec::new();
    let mut fracs = Vec::new();
    for (i, tick) in majors.iter().enumerate() {
        if let Some(b) = label_box(tick, start, end, tick_direction, style, dpi) {
            idx.push(i);
            boxes.push(b);
            fracs.push(tick.frac);
        }
    }
    let kept = bisect_keep(&boxes, &fracs);
    let mut keep = vec![false; majors.len()];
    for (k, &i) in idx.iter().enumerate() {
        keep[i] = kept[k];
    }
    keep
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_linear_axis_at(
    scene: &mut dyn SceneBuilder,
    start: Point,
    end: Point,
    tick_direction: (f64, f64),
    majors: &[AxisTick],
    minors: &[(usize, f64)],
    style: &AxisChromeStyle,
    dpi: f64,
) {
    let (tx, ty) = tick_direction;

    // The filter clip for a stroke group: the axis span extended along
    // the tick direction, inflated by the stroke's own width.
    let stroke_bounds = |tick_len: f64, stroke_w: f64| {
        let mut b = Rect::from_points(start, end);
        b = b.union_pt(Point::new(start.x + tick_len * tx, start.y + tick_len * ty));
        b = b.union_pt(Point::new(end.x + tick_len * tx, end.y + tick_len * ty));
        b.inflate(stroke_w / 2.0, stroke_w / 2.0)
    };

    // Baseline.
    if let Some(brush) = &style.line_brush {
        scene.push_pick_scope(&part_scope(PlotPart::AxisLine));
        let draw = |scene: &mut dyn SceneBuilder| {
            stroke_segment_styled(
                scene,
                &style.line_stroke,
                style.line_style,
                brush,
                start,
                end,
            );
        };
        match &style.line_filter {
            Some(filter) => filter.wrap(scene, stroke_bounds(0.0, style.line_stroke.width), draw),
            None => draw(scene),
        }
        scene.pop_pick_scope();
    }

    // Minor ticks first so a major drawn at the same frac wins.
    if let Some(brush) = &style.minor_brush {
        // The part frame is hoisted out of the loop: every minor tick is the
        // same part, and one group per tick would nest the SVG output two
        // deep for nothing.
        scene.push_pick_scope(&part_scope(PlotPart::AxisMinorTick));
        let draw = |scene: &mut dyn SceneBuilder| {
            for &(break_index, frac) in minors {
                if !frac.is_finite() || !(0.0..=1.0).contains(&frac) {
                    continue;
                }
                let pos = lerp(start, end, frac);
                let tick_end = Point::new(
                    pos.x + style.minor_tick_length_px * tx,
                    pos.y + style.minor_tick_length_px * ty,
                );
                scene.push_pick_scope(&item_scope(break_index as u32));
                stroke_segment_styled(
                    scene,
                    &style.minor_stroke,
                    style.minor_style,
                    brush,
                    pos,
                    tick_end,
                );
                scene.pop_pick_scope();
            }
        };
        // The ticks blur or shadow as one group, the way the element
        // styles them.
        match &style.minor_tick_filter {
            Some(filter) if !minors.is_empty() => filter.wrap(
                scene,
                stroke_bounds(style.minor_tick_length_px, style.minor_stroke.width),
                draw,
            ),
            _ => draw(scene),
        }
        scene.pop_pick_scope();
    }

    // Tick marks draw for every break; labels draw only where they
    // fit — culling drops the ones that would overlap a survivor.
    let label_keep = if style.draw_labels {
        cull_overlapping_labels(majors, start, end, tick_direction, style, dpi)
    } else {
        Vec::new()
    };

    // Major ticks, as one group like the minors: the ticks are disjoint,
    // so one layer reads the same as a layer per tick at a fraction of
    // the cost.
    let in_rail = |frac: f64| frac.is_finite() && (0.0..=1.0).contains(&frac);
    if let Some(tick_brush) = &style.tick_brush {
        scene.push_pick_scope(&part_scope(PlotPart::AxisTick));
        let draw = |scene: &mut dyn SceneBuilder| {
            for tick in majors.iter().filter(|t| in_rail(t.frac)) {
                let pos = lerp(start, end, tick.frac);
                let tick_end = Point::new(
                    pos.x + style.tick_length_px * tx,
                    pos.y + style.tick_length_px * ty,
                );
                scene.push_pick_scope(&item_scope(tick.break_index as u32));
                stroke_segment_styled(
                    scene,
                    &style.tick_stroke,
                    style.tick_style,
                    tick_brush,
                    pos,
                    tick_end,
                );
                scene.pop_pick_scope();
            }
        };
        match &style.tick_filter {
            Some(filter) if majors.iter().any(|t| in_rail(t.frac)) => filter.wrap(
                scene,
                stroke_bounds(style.tick_length_px, style.tick_stroke.width),
                draw,
            ),
            _ => draw(scene),
        }
        scene.pop_pick_scope();
    }

    // Labels, likewise one group: each is placed first so the group's
    // layer clips to the union of their boxes.
    if style.draw_labels {
        let placed: Vec<(usize, PlacedAxisLabel)> = majors
            .iter()
            .enumerate()
            .filter(|&(i, tick)| in_rail(tick.frac) && label_keep.get(i).copied().unwrap_or(false))
            .map(|(_, tick)| {
                // Labels sit on the side the tick extends to, with a
                // small gap.
                let pos = lerp(start, end, tick.frac);
                let (anchor, direction) = label_anchor(pos, tick_direction, style);
                let label = place_axis_label(
                    &tick.label,
                    &style.text_style,
                    style.rich.as_ref(),
                    AxisLabelAt { anchor, direction },
                    dpi,
                );
                (tick.break_index, label)
            })
            .collect();
        draw_placed_labels(
            scene,
            &placed,
            &style.text_brush,
            style.text_outline.as_ref(),
            style.text_filter.as_ref(),
        );
    }
}

/// Draw a rail's placed tick labels under one
/// [`PlotPart::AxisTickLabel`] frame, each in its break's item frame,
/// with the tick-label element's filter applied to the group as one
/// layer clipped to the union of the labels' boxes.
pub(crate) fn draw_placed_labels(
    scene: &mut dyn SceneBuilder,
    placed: &[(usize, PlacedAxisLabel)],
    brush: &Brush,
    outline: Option<&crate::plot::chrome::text::TextOutline>,
    filter: Option<&crate::plot::chrome::ElementFilterCtx>,
) {
    let Some(bounds) = placed
        .iter()
        .map(|(_, label)| label.bounds())
        .reduce(|a, b| a.union(b))
    else {
        return;
    };
    scene.push_pick_scope(&part_scope(PlotPart::AxisTickLabel));
    let draw = |scene: &mut dyn SceneBuilder| {
        for (break_index, label) in placed {
            scene.push_pick_scope(&item_scope(*break_index as u32));
            label.draw(scene, brush, outline, None);
            scene.pop_pick_scope();
        }
    };
    match filter {
        Some(filter) => filter.wrap(scene, bounds, draw),
        None => draw(scene),
    }
    scene.pop_pick_scope();
}

/// Anchor + direction for [`draw_axis_label`]. `anchor` is where the
/// label's **near edge** should sit; `direction` is the unit vector
/// (screen space) pointing away from the axis line — the side of the
/// anchor the label extends into.
pub(crate) struct AxisLabelAt {
    pub anchor: Point,
    pub direction: (f64, f64),
}

/// Draw a label whose **near edge** sits at `at.anchor`, with the
/// label extending in `at.direction`. Quadrant-aware: cardinal
/// directions centre the label on the perpendicular axis; diagonal
/// directions anchor at a corner.
///
/// Serves any label anchored this way — a legend key's label, for one;
/// axis rails place their labels through [`place_axis_label`] so the
/// whole rail can share one filter layer.
///
/// `outline`, when present, is emitted as a stroke-only pass behind
/// the fill.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_axis_label(
    scene: &mut dyn SceneBuilder,
    text: &str,
    style: &TextStyle,
    brush: &Brush,
    outline: Option<&crate::plot::chrome::text::TextOutline>,
    // `Some` reads the label as markdown. The sheet carries the
    // outline in that case, so `outline` applies to the plain path
    // only — see [`crate::plot::chrome::text::ChromeRun::draw`].
    rich: Option<&RichChrome>,
    at: AxisLabelAt,
    dpi: f64,
    // The filter of the text element styling this label — the tick
    // text on an axis, the legend text in a key — honored around the
    // draw.
    filter: Option<&crate::plot::chrome::ElementFilterCtx>,
) {
    place_axis_label(text, style, rich, at, dpi).draw(scene, brush, outline, filter);
}

/// A shaped axis or key label with its top-left corner resolved — the first
/// half of [`draw_axis_label`], split out so a rail can bound all its
/// labels before drawing any.
pub(crate) struct PlacedAxisLabel {
    /// The shaped label.
    run: ChromeRun,
    /// Left edge of the label's line box, px.
    x: f64,
    /// Top edge of the label's line box, px.
    y: f64,
}

impl PlacedAxisLabel {
    /// The label's line box in scene px — the rect a filter layer
    /// around it inflates from.
    pub(crate) fn bounds(&self) -> Rect {
        Rect::new(
            self.x,
            self.y,
            self.x + self.run.width(),
            self.y + self.run.line_box_height(),
        )
    }

    /// Paint the label, honoring `filter` around this label alone.
    pub(crate) fn draw(
        &self,
        scene: &mut dyn SceneBuilder,
        brush: &Brush,
        outline: Option<&crate::plot::chrome::text::TextOutline>,
        filter: Option<&crate::plot::chrome::ElementFilterCtx>,
    ) {
        self.run.draw(
            scene,
            self.x,
            self.y,
            brush,
            outline,
            Affine::IDENTITY,
            PickId::Skip,
            filter,
        );
    }
}

/// Shape `text` and place it the way [`draw_axis_label`] does, without
/// drawing it.
pub(crate) fn place_axis_label(
    text: &str,
    style: &TextStyle,
    rich: Option<&RichChrome>,
    at: AxisLabelAt,
    dpi: f64,
) -> PlacedAxisLabel {
    let run = ChromeRun::shape(text, style, dpi, rich);
    // Tick labels draw on one line, so the anchoring width is the
    // natural laid-out width. `width_hint` reports the longest
    // unbreakable cluster instead — a wrap lower bound that
    // undershoots any label carrying a space and slides it off its
    // tick.
    let label_w = run.width();
    // Use the cap-height band as the "visible height" for vertical
    // positioning — numeric and uppercase labels (the common case
    // for ticks + discrete key labels) then centre on their ink
    // rather than on the full font line-height (which reserves
    // descender space the glyphs don't occupy and shifts the
    // visual centre too low). `baseline - cap_h` is the distance
    // from the layout's top edge to the cap-top; the baseline
    // offset already absorbs any half-leading.
    let baseline = run.baseline_offset();
    let cap_h = run.cap_height();
    let cap_top_offset = baseline - cap_h;

    let (dir_x, dir_y) = snapped_label_dir(at.direction);

    // Anchor on the cap-band centre / edges:
    //   dir_y =  0 → cap centre lands on anchor.y
    //   dir_y >  0 → cap top    lands on anchor.y (label extends down)
    //   dir_y <  0 → baseline   lands on anchor.y (label extends up)
    let label_cx = at.anchor.x + dir_x * label_w * 0.5;
    let label_cy = at.anchor.y + dir_y * cap_h * 0.5;

    let x = label_cx - label_w * 0.5;
    let y = label_cy - cap_h * 0.5 - cap_top_offset;
    PlacedAxisLabel { run, x, y }
}

fn lerp(a: Point, b: Point, t: f64) -> Point {
    Point::new(a.x + t * (b.x - a.x), a.y + t * (b.y - a.y))
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::rgb;
    use crate::scene::recording::{Op, RecordingScene};

    #[test]
    fn a_dropped_break_leaves_a_gap_rather_than_shifting_later_ticks() {
        use crate::plot::scale;
        use crate::scales::value::Value;

        // Breaks 1 and 3 are unmappable on a continuous scale, so the rail
        // draws three ticks out of five.
        let sc = scale::continuous(0.0..=1.0).with_breaks(vec![
            Value::Number(0.0),
            Value::String("nope".into()),
            Value::Number(0.5),
            Value::Null,
            Value::Number(1.0),
        ]);
        let breaks = sc.breaks(5);
        let ticks = axis_ticks(&breaks, &sc);

        assert_eq!(ticks.len(), 3);
        // The survivors report where they sit in `breaks`, not where they
        // sit in the drawn set. Numbering the survivors would give 0, 1, 2.
        assert_eq!(
            ticks.iter().map(|t| t.break_index).collect::<Vec<_>>(),
            vec![0, 2, 4]
        );
        // And each index really does address the break it came from.
        for t in &ticks {
            assert_eq!(sc.format(&breaks[t.break_index]), t.label);
        }
    }

    const DPI: f64 = 96.0;
    /// A label with a break opportunity next to a same-shape control
    /// that has none — the pair isolates wrap-width effects from
    /// ordinary label width.
    const SPACED: &str = "Species: setosa";
    const UNSPACED: &str = "SpeciesZsetosa";

    fn style() -> TextStyle {
        TextStyle::new(9.0)
    }

    /// Laid-out width of `text` at the test style — the width the draw
    /// pass puts on screen.
    fn drawn_width(text: &str) -> f64 {
        ChromeRun::shape(text, &style(), DPI, None).width()
    }

    /// Leftmost glyph pen position across every emitted run, which is
    /// where the label's near edge landed.
    fn left_edge(scene: &RecordingScene) -> f64 {
        let mut min_x = f64::INFINITY;
        for op in &scene.ops {
            if let Op::DrawGlyphs(run) = op {
                for g in &run.glyphs {
                    min_x = min_x.min(g.x as f64);
                }
            }
        }
        assert!(min_x.is_finite(), "no glyphs emitted");
        min_x
    }

    fn draw(text: &str, direction: (f64, f64), anchor: Point) -> RecordingScene {
        let mut scene = RecordingScene::default();
        draw_axis_label(
            &mut scene,
            text,
            &style(),
            &Brush::Solid(rgb(0.0, 0.0, 0.0)),
            None,
            None,
            AxisLabelAt { anchor, direction },
            DPI,
            None,
        );
        scene
    }

    /// The markdown context a themed axis with `markdown` on resolves
    /// to, at the same style the plain helpers use.
    fn markdown_ctx() -> crate::plot::chrome::text::RichChrome {
        let theme = crate::plot::theme::Theme::default();
        let el = crate::plot::theme::TextElement {
            markdown: Some(true),
            ..Default::default()
        };
        crate::plot::chrome::text::rich_chrome_for(
            &el,
            &theme,
            DPI,
            &crate::image_registry::no_images(),
        )
        .expect("markdown is on")
    }

    fn draw_markdown(text: &str, direction: (f64, f64), anchor: Point) -> RecordingScene {
        let ctx = markdown_ctx();
        let mut scene = RecordingScene::default();
        draw_axis_label(
            &mut scene,
            text,
            &style(),
            &Brush::Solid(rgb(0.0, 0.0, 0.0)),
            None,
            Some(&ctx),
            AxisLabelAt { anchor, direction },
            DPI,
            None,
        );
        scene
    }

    /// Filters on the axis's elements wrap each part — baseline, ticks,
    /// labels — in its own filter layer, one per part rather than one
    /// per break.
    #[test]
    fn filtered_axis_elements_wrap_each_part_in_a_filter_layer() {
        use crate::plot::theme::{Element, LineElement, TextElement};
        use crate::scene::recording::Op;

        let blur = || agalma::filter::Filter::blur(agalma::length::Length::Abs(2.0));
        let mut theme = crate::plot::theme::Theme::default();
        theme.plot.axis.all.line = Element::Set(LineElement {
            filter: Some(blur()),
            ..Default::default()
        });
        theme.plot.axis.all.ticks = Element::Set(LineElement {
            filter: Some(blur()),
            ..Default::default()
        });
        theme.plot.axis.all.text = Element::Set(TextElement {
            filter: Some(blur()),
            ..Default::default()
        });

        let resolved = theme.resolved_axis(0, 0);
        let style = AxisChromeStyle::from_resolved(
            &resolved,
            &theme,
            DPI,
            11.0,
            &crate::image_registry::no_images(),
        );
        let majors = [0.1, 0.5, 0.9].map(|frac| AxisTick {
            break_index: 0,
            frac,
            label: format!("{}", frac * 10.0),
        });
        let mut scene = RecordingScene::default();
        draw_linear_axis_at(
            &mut scene,
            Point::new(0.0, 10.0),
            Point::new(100.0, 10.0),
            (0.0, 1.0),
            &majors,
            &[],
            &style,
            DPI,
        );
        let layers = scene
            .draw_ops()
            .filter(|op| matches!(op, Op::PushFilterLayer { .. }))
            .count();
        assert_eq!(
            layers, 3,
            "baseline, ticks and labels each take one filter layer, however many breaks"
        );
    }

    fn glyph_count(scene: &RecordingScene) -> usize {
        scene
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::DrawGlyphs(run) => Some(run.glyphs.len()),
                _ => None,
            })
            .sum()
    }

    #[test]
    fn a_markdown_break_label_reads_its_markers_as_syntax() {
        let anchor = Point::new(200.0, 100.0);
        let plain = glyph_count(&draw("**hi**", (0.0, 1.0), anchor));
        let md = glyph_count(&draw_markdown("**hi**", (0.0, 1.0), anchor));
        assert_eq!(plain, 6, "the plain path draws the asterisks");
        assert_eq!(md, 2, "the markdown path emboldens `hi` instead");
    }

    /// The markdown path anchors on the same cap band as the plain
    /// one, so a label doesn't jump when a theme turns markdown on.
    #[test]
    fn a_markdown_break_label_sits_where_the_plain_one_does() {
        let anchor = Point::new(200.0, 100.0);
        let plain = &draw("hi", (0.0, 1.0), anchor);
        let md = &draw_markdown("hi", (0.0, 1.0), anchor);
        let (px, py) = first_glyph(plain);
        let (mx, my) = first_glyph(md);
        assert!(
            (px - mx).abs() < 0.5 && (py - my).abs() < 0.5,
            "plain at ({px}, {py}), markdown at ({mx}, {my})"
        );
    }

    /// Screen position of the first glyph emitted. The rich path
    /// carries placement on the run's transform rather than in the
    /// glyph offsets, so both have to be composed to compare the two.
    fn first_glyph(scene: &RecordingScene) -> (f64, f64) {
        for op in &scene.ops {
            if let Op::DrawGlyphs(run) = op {
                if let Some(g) = run.glyphs.first() {
                    let p = run.transform * Point::new(g.x as f64, g.y as f64);
                    return (p.x, p.y);
                }
            }
        }
        panic!("no glyphs emitted");
    }

    #[test]
    fn bottom_axis_label_centres_on_its_tick() {
        let anchor = Point::new(200.0, 100.0);
        for text in [SPACED, UNSPACED] {
            let scene = draw(text, (0.0, 1.0), anchor);
            let centre = left_edge(&scene) + drawn_width(text) * 0.5;
            assert!(
                (centre - anchor.x).abs() < 0.5,
                "{text:?} centred at {centre}, tick at {}",
                anchor.x
            );
        }
    }

    #[test]
    fn left_axis_label_ends_at_its_tick() {
        let anchor = Point::new(200.0, 100.0);
        for text in [SPACED, UNSPACED] {
            let scene = draw(text, (-1.0, 0.0), anchor);
            let right = left_edge(&scene) + drawn_width(text);
            assert!(
                (right - anchor.x).abs() < 0.5,
                "{text:?} ends at {right}, tick at {}",
                anchor.x
            );
        }
    }

    // ── overlap culling ──

    fn axis_box(cx: f64, cy: f64, hw: f64, hh: f64) -> LabelBox {
        LabelBox {
            cx,
            cy,
            hw,
            hh,
            cos: 1.0,
            sin: 0.0,
        }
    }

    fn rotated_box(cx: f64, cy: f64, hw: f64, hh: f64, deg: f64) -> LabelBox {
        let rad = deg.to_radians();
        LabelBox {
            cx,
            cy,
            hw,
            hh,
            cos: rad.cos(),
            sin: rad.sin(),
        }
    }

    #[test]
    fn axis_aligned_boxes_overlap_only_when_they_touch() {
        let a = axis_box(0.0, 0.0, 1.0, 0.5);
        assert!(a.overlaps(&axis_box(1.5, 0.0, 1.0, 0.5)));
        assert!(!a.overlaps(&axis_box(3.0, 0.0, 1.0, 0.5)));
        assert!(!a.overlaps(&axis_box(0.0, 2.0, 5.0, 0.5)));
    }

    #[test]
    fn rotated_boxes_are_not_judged_by_their_bounding_boxes() {
        // Long thin labels at 45°: the axis-aligned bounding boxes
        // overlap well before the labels do, and keep overlapping
        // after the labels have separated along the text axis.
        let a = rotated_box(0.0, 0.0, 4.0, 0.5, 45.0);
        let near = rotated_box(2.2, 2.2, 4.0, 0.5, 45.0);
        let far = rotated_box(6.0, 6.0, 4.0, 0.5, 45.0);
        assert!(a.overlaps(&near), "centres 3.1 apart along the text axis");
        assert!(
            !a.overlaps(&far),
            "centres 8.5 apart along the text axis — the AABB still overlaps"
        );
    }

    #[test]
    fn bisection_keeps_an_even_subset() {
        // Five labels, each wide enough to overlap its neighbour but
        // not its next-neighbour: the even subset survives.
        let boxes: Vec<_> = (0..5)
            .map(|i| axis_box(i as f64 * 10.0, 0.0, 6.0, 1.0))
            .collect();
        let fracs: Vec<_> = (0..5).map(|i| i as f64 / 4.0).collect();
        let keep = bisect_keep(&boxes, &fracs);
        assert_eq!(keep, vec![true, false, true, false, true]);
    }

    #[test]
    fn bisection_keeps_terminal_labels_even_when_they_overlap() {
        let boxes = vec![axis_box(0.0, 0.0, 10.0, 1.0), axis_box(5.0, 0.0, 10.0, 1.0)];
        let fracs = vec![0.0, 1.0];
        assert_eq!(bisect_keep(&boxes, &fracs), vec![true, true]);
    }

    #[test]
    fn bisection_prefers_the_spatial_midpoint_over_the_index_midpoint() {
        // Breaks bunched at the left end: the first interior try is
        // the break nearest the gap's spatial midpoint (frac 0.5),
        // not the middle index.
        let fracs = vec![0.0, 0.1, 0.2, 0.5, 1.0];
        let boxes: Vec<_> = fracs
            .iter()
            .map(|f| axis_box(f * 100.0, 0.0, 1.0, 1.0))
            .collect();
        let keep = bisect_keep(&boxes, &fracs);
        assert!(
            keep[3],
            "the label at frac 0.5 is the gap's spatial midpoint"
        );
        assert!(keep.iter().all(|&k| k), "nothing overlaps, so all fit");
    }

    #[test]
    fn bisection_drops_a_gap_whose_midpoint_fails() {
        // The midpoint of (0, 1) overlaps the terminal at 0, so the
        // whole gap is dropped even though no other label exists.
        let boxes = vec![
            axis_box(0.0, 0.0, 10.0, 1.0),
            axis_box(9.0, 0.0, 1.0, 1.0),
            axis_box(100.0, 0.0, 1.0, 1.0),
        ];
        let fracs = vec![0.0, 0.09, 1.0];
        assert_eq!(bisect_keep(&boxes, &fracs), vec![true, false, true]);
    }

    /// An axis style resolved from the default theme, the way a
    /// Bottom x-axis sees it.
    fn chrome_style() -> (crate::plot::theme::Theme, AxisChromeStyle) {
        let theme = crate::plot::theme::Theme::default();
        let resolved = theme.resolved_axis(0, 0);
        let style = AxisChromeStyle::from_resolved(
            &resolved,
            &theme,
            DPI,
            crate::plot::chrome::root_text_pt(&theme),
            &crate::image_registry::no_images(),
        );
        (theme, style)
    }

    fn glyph_run_count(scene: &RecordingScene) -> usize {
        scene
            .ops
            .iter()
            .filter(|op| matches!(op, Op::DrawGlyphs(_)))
            .count()
    }

    #[test]
    fn crowded_labels_are_culled_but_their_ticks_still_draw() {
        let (_theme, style) = chrome_style();
        let long: String = "label-".repeat(4);
        let majors: Vec<AxisTick> = (0..8)
            .map(|i| AxisTick {
                break_index: i,
                frac: i as f64 / 7.0,
                label: format!("{long}{i}"),
            })
            .collect();
        let mut scene = RecordingScene::default();
        let start = Point::new(0.0, 0.0);
        let end = Point::new(400.0, 0.0);
        draw_linear_axis_at(
            &mut scene,
            start,
            end,
            (0.0, 1.0),
            &majors,
            &[],
            &style,
            DPI,
        );
        let runs = glyph_run_count(&scene);
        assert!(
            runs < majors.len(),
            "8 labels of ~150px on a 400px rail cannot all fit ({runs} drawn)"
        );
        assert!(runs >= 2, "at least the terminal labels survive");

        // Every break keeps its tick mark even when its label drops.
        let ticks = scene
            .ops
            .iter()
            .filter(|op| matches!(op, Op::Stroke { .. }))
            .count();
        assert_eq!(ticks, majors.len());

        // The terminal labels are among the survivors: some glyph
        // lands in the leftmost and rightmost label footprints.
        let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
        for op in &scene.ops {
            if let Op::DrawGlyphs(run) = op {
                for g in &run.glyphs {
                    min_x = min_x.min(g.x as f64);
                    max_x = max_x.max(g.x as f64);
                }
            }
        }
        assert!(
            min_x < 10.0,
            "first label drawn near the rail start ({min_x})"
        );
        assert!(
            max_x > 390.0,
            "last label drawn near the rail end ({max_x})"
        );
    }

    /// Highest (smallest-y) and lowest glyph pen positions across
    /// every emitted run.
    fn glyph_y_extent(scene: &RecordingScene) -> (f64, f64) {
        let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
        for op in &scene.ops {
            if let Op::DrawGlyphs(run) = op {
                for g in &run.glyphs {
                    min_y = min_y.min(g.y as f64);
                    max_y = max_y.max(g.y as f64);
                }
            }
        }
        assert!(min_y.is_finite(), "no glyphs emitted");
        (min_y, max_y)
    }

    fn three_tick_axis(style: &AxisChromeStyle) -> RecordingScene {
        let majors: Vec<AxisTick> = (0..3)
            .map(|i| AxisTick {
                break_index: i,
                frac: i as f64 / 2.0,
                label: i.to_string(),
            })
            .collect();
        let mut scene = RecordingScene::default();
        draw_linear_axis_at(
            &mut scene,
            Point::new(0.0, 0.0),
            Point::new(400.0, 0.0),
            (0.0, 1.0),
            &majors,
            &[],
            style,
            DPI,
        );
        scene
    }

    /// A Bottom axis's tick direction points down (+y); `Inside`
    /// labels must land above the baseline, outside ones below it.
    #[test]
    fn inside_labels_flip_to_the_other_side_of_the_baseline() {
        let (_theme, mut style) = chrome_style();
        let outside = three_tick_axis(&style);
        let (_, out_max) = glyph_y_extent(&outside);
        assert!(out_max > 0.0, "outside labels sit below the baseline");

        style.label_location = crate::plot::theme::TitleLocation::Inside;
        let inside = three_tick_axis(&style);
        let (_, in_max) = glyph_y_extent(&inside);
        assert!(
            in_max < 0.0,
            "inside labels sit entirely above the baseline ({in_max})"
        );
    }

    /// An inward tick (negative length) pushes an inside label rail
    /// further in by exactly the tick's length.
    #[test]
    fn an_inward_tick_pushes_inside_labels_past_its_end() {
        let (_theme, mut style) = chrome_style();
        style.label_location = crate::plot::theme::TitleLocation::Inside;
        style.tick_length_px = 0.0;
        let flush = three_tick_axis(&style);
        let (_, flush_max) = glyph_y_extent(&flush);

        style.tick_length_px = -10.0;
        let ticked = three_tick_axis(&style);
        let (_, ticked_max) = glyph_y_extent(&ticked);

        assert!(
            (flush_max - ticked_max - 10.0).abs() < 0.5,
            "labels moved {}px, expected 10",
            flush_max - ticked_max
        );
    }

    #[test]
    fn spaced_labels_all_survive() {
        let (_theme, style) = chrome_style();
        let majors: Vec<AxisTick> = (0..4)
            .map(|i| AxisTick {
                break_index: i,
                frac: i as f64 / 3.0,
                label: i.to_string(),
            })
            .collect();
        let mut scene = RecordingScene::default();
        draw_linear_axis_at(
            &mut scene,
            Point::new(0.0, 0.0),
            Point::new(400.0, 0.0),
            (0.0, 1.0),
            &majors,
            &[],
            &style,
            DPI,
        );
        assert_eq!(glyph_run_count(&scene), majors.len());
    }

    #[test]
    fn themed_grid_dash_pattern_reaches_stroke() {
        // theme.plot.panel_grid_major with a dashed linetype produces a
        // non-empty `Stroke::dash_pattern` on the chrome-built stroke,
        // proving linetype actually wires through to the renderer.
        use crate::plot::theme::{Length, LengthAnchors, LineElement};
        use agalma::style::LinetypeStep;
        use std::sync::Arc;

        let element = LineElement {
            linewidth_pt: Some(Length::Abs(1.0)),
            linetype: Some(Arc::from([LinetypeStep::Dash(4.0), LinetypeStep::Gap(2.0)])),
            ..LineElement::default()
        };
        let stroke = stroke_from_line_element(
            &element,
            &LineElement::default(),
            96.0,
            LengthAnchors::DEFAULT,
        );
        assert!(
            !stroke.dash_pattern.is_empty(),
            "dashed LineElement must produce a non-empty stroke dash pattern"
        );
        assert_eq!(stroke.dash_pattern.len(), 2);
    }
}
