//! Axis rendering. Pre-shapes tick labels via [`crate::text::TextRun`],
//! reports their dimensions as a [`Measure`] for the composition solver,
//! and strokes the tick marks + labels at draw time.
//!
//! Conventions:
//!
//! - All tick labels are horizontal (no rotation). Wide labels on a
//!   vertical axis grow the axis chrome column.
//! - Tick mark length, label gap, and font size are pulled from the
//!   theme's resolved `AxisChromeStyle` — the same style the renderer
//!   uses at draw time, so the slot reservation matches the visible
//!   chrome.
//! - Tick labels use the scale's own [`Scale::format`], which renders
//!   numeric values via `{n}` Display and temporal values in calendar
//!   form (YYYY-MM-DD etc.).

use crate::geometry::{Point, Rect};
use crate::layout::{Measure, WidthHint};
use crate::plot::chrome::linear_axis::{
    axis_minor_ticks, axis_ticks, draw_linear_axis_at, AxisChromeStyle,
};
use crate::plot::scale::Scale;
use crate::plot::theme::Theme;
use crate::scales::breaks::DEFAULT_BREAK_COUNT;
use crate::scales::value::Value;
use crate::scene::SceneBuilder;

use crate::scales::chrome::AxisSide;

// ─── Axis spec (high-level Plot surface) ─────────────────────────────────────

/// Stable identifier returned by [`crate::plot::Plot::add_axis`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AxisId(u32);

impl AxisId {
    pub(crate) fn new(raw: u32) -> Self {
        Self(raw)
    }

    /// The raw handle value. Opaque — useful only as a key, and not
    /// comparable across plots.
    pub fn raw(self) -> u32 {
        self.0
    }
}

/// One axis attached to a [`Plot`](crate::plot::Plot). Built
/// manually by the caller — `Plot` doesn't infer any default axes
/// from its channel bindings.
///
/// Both the rail (`scale_name`) and the `title` are optional. A
/// title-only axis (rail = `None`, title = `Some`) reserves the
/// title slot for an axis whose rail has been suppressed.
#[derive(Clone, Debug)]
pub struct Axis {
    /// Scale that supplies the breaks + map for the rail. `None`
    /// means "no rail" — the title (if any) still renders.
    scale_name: Option<String>,
    placement: AxisPlacement,
    title: Option<String>,
    /// Stand-in text shown (greyed, italic, underlined) while the title
    /// is unset — viewer chrome, never document state.
    title_placeholder: Option<String>,
    /// Handle minted when the axis is attached to a plot. `None` while
    /// the axis is still free-standing — the caller holds the [`AxisId`]
    /// that [`Plot::add_axis`](crate::plot::Plot::add_axis) returns, and
    /// storing it here is what lets the draw walk report it back.
    id: Option<AxisId>,
}

/// Where an axis sits relative to its plot.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AxisPlacement {
    /// Standard rectilinear axis along one of the panel's four
    /// edges. Wired into the corresponding patch slot via
    /// [`measure`] + [`draw`].
    Cartesian(AxisSide),
    /// Radius axis along a spoke at `theta_frac ∈ [0, 1]` on a
    /// polar projection. The spoke direction is computed via the
    /// projection's `unit_position` so it follows the polygon edge
    /// on chord-style projections.
    PolarRadius { theta_frac: f64 },
    /// Angular axis along the projection's outer or inner ring.
    /// The inner variant is silently skipped when the projection
    /// has `inner_radius_frac == 0` (no hole, no inner ring), so a
    /// single axis definition works for both disk and ring layouts.
    PolarAngular(PolarRing),
}

/// Which ring an angular axis runs along.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PolarRing {
    Outer,
    Inner,
}

impl Axis {
    /// Axis with a rail driven by `scale_name`. Add a title via
    /// [`Self::title`].
    pub fn rail(scale_name: impl Into<String>, placement: AxisPlacement) -> Self {
        Self {
            scale_name: Some(scale_name.into()),
            placement,
            title: None,
            title_placeholder: None,
            id: None,
        }
    }

    /// Title-only axis — reserves the matching title slot
    /// (cartesian) or renders an inline title (polar) without
    /// drawing a rail. Use when the rail would be visual noise but
    /// the slot still needs a label.
    pub fn title_only(title: impl Into<String>, placement: AxisPlacement) -> Self {
        Self {
            scale_name: None,
            placement,
            title: Some(title.into()),
            title_placeholder: None,
            id: None,
        }
    }

    /// Attach a title to an existing axis. Cartesian axes draw the
    /// title into the matching patch
    /// [`Slot::AxisLeftTitle`](crate::composition::Slot) /
    /// `AxisBottomTitle` / etc.; polar axes render it inline.
    pub fn title(mut self, t: impl Into<String>) -> Self {
        self.title = Some(t.into());
        self
    }

    /// Name of the scale driving the rail, or `None` when the axis
    /// has no rail.
    pub fn scale_name(&self) -> Option<&str> {
        self.scale_name.as_deref()
    }

    /// Where the axis sits relative to its plot.
    /// Handle this axis was attached under, or `None` if it has not been
    /// attached to a plot.
    pub fn id(&self) -> Option<AxisId> {
        self.id
    }

    /// Record the handle minted at attach time.
    pub(crate) fn set_id(&mut self, id: AxisId) {
        self.id = Some(id);
    }

    pub fn placement(&self) -> AxisPlacement {
        self.placement
    }

    /// The axis title, or `None` when the axis carries no title.
    pub fn title_ref(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// Replace or clear the axis's title after construction.
    pub fn set_title(&mut self, title: Option<String>) {
        self.title = title;
    }

    /// Set or clear the stand-in text drawn while the axis has no title.
    /// A placeholder participates in layout exactly like the real title
    /// but renders greyed, italic and underlined; it is viewer chrome,
    /// never written to a document.
    pub fn set_title_placeholder(&mut self, text: Option<String>) {
        self.title_placeholder = text;
    }

    /// The title text to render, and whether it is the placeholder
    /// stand-in rather than a real title.
    pub(crate) fn title_or_placeholder(&self) -> Option<(&str, bool)> {
        self.title
            .as_deref()
            .map(|t| (t, false))
            .or_else(|| self.title_placeholder.as_deref().map(|t| (t, true)))
    }
}

// ─── AxisMeasure ─────────────────────────────────────────────────────────────

/// Snapshot of an axis's chrome footprint. Holds shaped TextRuns for each
/// tick label so the layout solver can size the chrome track without
/// reshaping per query. The same labels are reshaped at draw time —
/// shaping is cheap, but a future per-channel cache (`Scale::generation`
/// hook) will eliminate the duplicate work.
pub(crate) struct AxisMeasure {
    side: AxisSide,
    /// (max label width across all ticks, in px at the dpi captured at
    /// construction). Computed once.
    max_label_w_px: f64,
    /// (max label height across all ticks, in px at the dpi captured at
    /// construction). Computed once.
    max_label_h_px: f64,
    /// Resolved tick length, px — signed, since the reservation
    /// differs per side: an inside label rail reserves only the
    /// outward (positive) extent, an outside rail the magnitude.
    tick_length_px: f64,
    /// Resolved minor tick length, px, same sign convention. Reserved
    /// alongside the major length — either tier can be the longer one.
    minor_tick_length_px: f64,
    /// Resolved gap between tick end and label near-edge, px.
    gap_px: f64,
    /// False when the theme blanks the tick text: no labels draw, so
    /// neither the label rail nor its gap reserves space.
    draw_labels: bool,
    /// Which side of the baseline the label rail draws on. `Inside`
    /// labels sit within the panel and shrink the reservation to the
    /// outward tick extent.
    label_location: crate::plot::theme::TitleLocation,
}

impl AxisMeasure {
    fn new(scale: &Scale, side: AxisSide, dpi: f64, chrome_style: &AxisChromeStyle) -> Self {
        // The rail's extent isn't known until layout, so measure
        // shapes the default-count set; a spacing target resolves at
        // draw. The reservation is still sound — a different break
        // count changes how many labels there are, not how big each
        // is. Blank labels draw nothing, so they reserve nothing.
        let mut max_w: f64 = 0.0;
        let mut max_h: f64 = 0.0;
        if chrome_style.draw_labels {
            let breaks = scale.breaks(DEFAULT_BREAK_COUNT);
            for v in &breaks {
                if matches!(v, Value::Null) {
                    continue;
                }
                let label = scale.format(v);
                // Shaped through whichever pipeline the draw pass uses,
                // so the reserved rail matches what lands in it.
                let run = crate::plot::chrome::text::ChromeRun::shape(
                    &label,
                    &chrome_style.text_style,
                    dpi,
                    chrome_style.rich.as_ref(),
                );
                let h = run.line_box_height();
                // Tick labels render unwrapped — the natural width is the
                // actual draw width. `width_hint` returns the longest-
                // unbreakable-cluster bound (one word), which undershoots
                // multi-word labels and clips them at draw.
                let w = run.width();
                max_w = max_w.max(w);
                max_h = max_h.max(h);
            }
        }
        AxisMeasure {
            side,
            max_label_w_px: max_w,
            max_label_h_px: max_h,
            tick_length_px: chrome_style.tick_length_px,
            minor_tick_length_px: chrome_style.minor_tick_length_px,
            gap_px: chrome_style.gap_px,
            draw_labels: chrome_style.draw_labels,
            label_location: chrome_style.label_location,
        }
    }

    /// Outward tick extent, px: the longer of the major and minor
    /// lengths, since either can overshoot the other.
    fn outward_tick_px(&self) -> f64 {
        self.tick_length_px.max(self.minor_tick_length_px).max(0.0)
    }

    /// Inward tick extent, px — sign-flipped lengths draw into the
    /// panel, and again either tier can be the longer one.
    fn inward_tick_px(&self) -> f64 {
        (-self.tick_length_px.min(self.minor_tick_length_px)).max(0.0)
    }

    /// Thickness of the chrome the axis draws inside the panel edge,
    /// px: the inward tick extent plus, when the labels also draw
    /// inside, the gap and the label dimension along the axis's
    /// perpendicular. What an inside axis title must yield to.
    fn inside_rail_px(&self) -> f64 {
        let mut rail = self.inward_tick_px();
        if self.draw_labels
            && matches!(
                self.label_location,
                crate::plot::theme::TitleLocation::Inside
            )
        {
            let label_dim = if self.side.is_vertical() {
                self.max_label_w_px
            } else {
                self.max_label_h_px
            };
            rail += self.gap_px + label_dim;
        }
        rail
    }

    /// Total px contribution along the axis's perpendicular direction.
    /// For Left/Right axes this is the column width; for Bottom/Top it's
    /// the row height. An inside label rail draws over the panel and
    /// reserves nothing, so the reservation collapses to the outward
    /// tick extent.
    fn chrome_thickness_px(&self) -> f64 {
        if matches!(
            self.label_location,
            crate::plot::theme::TitleLocation::Inside
        ) {
            return self.outward_tick_px();
        }
        let tick_extent = self
            .tick_length_px
            .abs()
            .max(self.minor_tick_length_px.abs());
        if !self.draw_labels {
            return tick_extent;
        }
        let label_dim = if self.side.is_vertical() {
            self.max_label_w_px
        } else {
            self.max_label_h_px
        };
        tick_extent + self.gap_px + label_dim
    }
}

impl Measure for AxisMeasure {
    fn width_hint(&self, _dpi: f64) -> WidthHint {
        if self.side.is_vertical() {
            WidthHint::Min(self.chrome_thickness_px())
        } else {
            // Horizontal axes don't constrain column width.
            WidthHint::Min(0.0)
        }
    }

    fn height_at(&self, _width: f64, _dpi: f64) -> f64 {
        if self.side.is_horizontal() {
            self.chrome_thickness_px()
        } else {
            // Vertical axes inherit panel height; their cell doesn't
            // contribute to row sizing.
            0.0
        }
    }
}

// ─── Measure + draw ──────────────────────────────────────────────────────────

/// Pre-shape `scale`'s tick labels into a [`Measure`] cell suitable for
/// dropping into a [`composition::Patch`](crate::composition::Patch)
/// slot. The chrome style (label text style, tick / gap pixel sizes) is
/// resolved from `theme` against the channel + side derived from
/// `side`, so the slot reservation matches what [`draw`] emits.
pub fn measure(
    scale: &Scale,
    side: AxisSide,
    dpi: f64,
    theme: &Theme,
    images: &std::sync::Arc<crate::image_registry::ImageRegistry>,
) -> Box<dyn Measure> {
    let (ch, side_idx) = axis_side_to_channel_side(side);
    let resolved = theme.resolved_axis(ch, side_idx);
    let chrome_style = AxisChromeStyle::from_resolved(
        &resolved,
        theme,
        dpi,
        crate::plot::chrome::root_text_pt(theme),
        images,
    );
    Box::new(AxisMeasure::new(scale, side, dpi, &chrome_style))
}

/// The distance an inside axis title stands off the panel edge, px:
/// past whatever chrome the axis draws inside — inward ticks, and the
/// label rail when labels are also inside — plus the title gap. The
/// gap is what keeps the title clear of the baseline when nothing
/// else of the axis draws inside.
pub(crate) fn inside_title_inset(
    scale: &Scale,
    side: AxisSide,
    dpi: f64,
    theme: &Theme,
    images: &std::sync::Arc<crate::image_registry::ImageRegistry>,
) -> f64 {
    let (ch, side_idx) = axis_side_to_channel_side(side);
    let resolved = theme.resolved_axis(ch, side_idx);
    let chrome_style = AxisChromeStyle::from_resolved(
        &resolved,
        theme,
        dpi,
        crate::plot::chrome::root_text_pt(theme),
        images,
    );
    let rail = if chrome_style.draw_labels {
        AxisMeasure::new(scale, side, dpi, &chrome_style).inside_rail_px()
    } else {
        // Labels are blank; only inward ticks reach inside the panel.
        (-chrome_style
            .tick_length_px
            .min(chrome_style.minor_tick_length_px))
        .max(0.0)
    };
    rail + chrome_style.title_gap_px
}

/// Stroke tick marks and draw tick labels into `slot_rect`, mapping
/// the scale's breaks into panel-space pixels via `panel_rect`.
///
/// Conventions:
/// - For position scales (no output range), `scale.map_break(value)`
///   returns a `Value::Number` in `[0, 1]`; the geom-side convention
///   `px = panel.x0 + frac * panel_w` (and `panel.y1 - frac * panel_h`
///   for y, to flip pixels-grow-downward) applies here too.
/// - Tick marks stroke outward from the panel edge into `slot_rect`
///   (or inward, over the panel, when the theme's tick length is
///   negative).
/// - Labels anchor on the side the theme's `label_location` names:
///   outward into `slot_rect` by default, or just inside the panel
///   edge when `Inside`.
///
/// Silently does nothing if the scale has no input range, has empty
/// breaks, or the slot rect is degenerate.
#[allow(clippy::too_many_arguments)]
pub fn draw(
    scale: &Scale,
    scene: &mut dyn SceneBuilder,
    slot_rect: Rect,
    panel_rect: Rect,
    side: AxisSide,
    dpi: f64,
    theme: &Theme,
    images: &std::sync::Arc<crate::image_registry::ImageRegistry>,
) {
    let panel_w = panel_rect.x1 - panel_rect.x0;
    let panel_h = panel_rect.y1 - panel_rect.y0;
    if panel_w <= 0.0 || panel_h <= 0.0 {
        return;
    }
    // Tick density responds to the rail this draw actually has; a
    // count target ignores the extent by construction.
    let axis_len_pt = crate::plot::chrome::linear_axis::px_to_pt(
        match side {
            AxisSide::Bottom | AxisSide::Top => panel_w,
            AxisSide::Left | AxisSide::Right => panel_h,
        },
        dpi,
    );
    let breaks = scale.breaks_for_extent(axis_len_pt);
    if breaks.is_empty() {
        return;
    }

    // Translate the side + slot/panel layout into the linear-axis
    // primitives: baseline endpoints and the perpendicular tick
    // direction. `frac=0` corresponds to `start`; `frac=1` to
    // `end`. y axes flip so `frac=0` is at the panel BOTTOM.
    let (start, end, tick_direction) = match side {
        AxisSide::Bottom => (
            Point::new(panel_rect.x0, slot_rect.y0),
            Point::new(panel_rect.x1, slot_rect.y0),
            (0.0, 1.0),
        ),
        AxisSide::Top => (
            Point::new(panel_rect.x0, slot_rect.y1),
            Point::new(panel_rect.x1, slot_rect.y1),
            (0.0, -1.0),
        ),
        AxisSide::Left => (
            Point::new(slot_rect.x1, panel_rect.y1),
            Point::new(slot_rect.x1, panel_rect.y0),
            (-1.0, 0.0),
        ),
        AxisSide::Right => (
            Point::new(slot_rect.x0, panel_rect.y1),
            Point::new(slot_rect.x0, panel_rect.y0),
            (1.0, 0.0),
        ),
    };

    let majors = axis_ticks(&breaks, scale);
    let minors = axis_minor_ticks(&scale.minor_breaks_for_extent(axis_len_pt), scale);

    // The rail band: the slot plus the strip joining it to the panel
    // edge, recorded as a transparent target so a point anywhere on the
    // rail reports the axis, not whatever shows through the gaps between
    // ticks and labels.
    let band = match side {
        AxisSide::Bottom => slot_rect.union(Rect::new(
            panel_rect.x0,
            panel_rect.y1,
            panel_rect.x1,
            slot_rect.y0,
        )),
        AxisSide::Top => slot_rect.union(Rect::new(
            panel_rect.x0,
            slot_rect.y1,
            panel_rect.x1,
            panel_rect.y0,
        )),
        AxisSide::Left => slot_rect.union(Rect::new(
            slot_rect.x1,
            panel_rect.y0,
            panel_rect.x0,
            panel_rect.y1,
        )),
        AxisSide::Right => slot_rect.union(Rect::new(
            panel_rect.x1,
            panel_rect.y0,
            slot_rect.x0,
            panel_rect.y1,
        )),
    };
    scene.push_pick_scope(&crate::plot::pick::part_scope(
        crate::plot::pick::PlotPart::AxisRail,
    ));
    scene.fill(
        crate::path::FillRule::NonZero,
        crate::geometry::Affine::IDENTITY,
        &crate::Brush::Solid(crate::color::Color::TRANSPARENT),
        None,
        &crate::primitives::rect(band),
        crate::pick::PickId::Skip,
    );
    scene.pop_pick_scope();

    // Resolve the (channel, side) axis from the theme. Channel
    // is determined by which axis side this is — Bottom/Top
    // belong to channel 0 (x), Left/Right to channel 1 (y).
    // Side 0 / 1 within the channel selects between the two
    // possible axes for that channel.
    let (ch, side_idx) = axis_side_to_channel_side(side);
    let resolved = theme.resolved_axis(ch, side_idx);
    let style = AxisChromeStyle::from_resolved(
        &resolved,
        theme,
        dpi,
        crate::plot::chrome::root_text_pt(theme),
        images,
    );
    draw_linear_axis_at(
        scene,
        start,
        end,
        tick_direction,
        &majors,
        &minors,
        &style,
        dpi,
    );
}

/// Map an `AxisSide` to the projection-agnostic `(channel, side)`
/// indices the theme stores axis chrome under.
///
/// - `Bottom` → (0, 0): x-axis, primary side.
/// - `Top`    → (0, 1): x-axis, secondary side.
/// - `Left`   → (1, 0): y-axis, primary side.
/// - `Right`  → (1, 1): y-axis, secondary side.
pub(crate) fn axis_side_to_channel_side(side: AxisSide) -> (u8, u8) {
    match side {
        AxisSide::Bottom => (0, 0),
        AxisSide::Top => (0, 1),
        AxisSide::Left => (1, 0),
        AxisSide::Right => (1, 1),
    }
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plot::scale;
    use crate::scales::value::Value;
    use crate::scene::recording::{Op, RecordingScene};

    #[test]
    fn attaching_an_axis_records_the_handle_it_was_given() {
        use crate::composition::{beside, Patch as CompPatch};
        let comp = beside(CompPatch::new("a"), CompPatch::new("b"));
        let mut plot = crate::plot::Plot::new(&comp, "a");

        // Free-standing: no handle yet.
        let axis = Axis::rail("x", AxisPlacement::Cartesian(AxisSide::Bottom));
        assert_eq!(axis.id(), None);

        let first = plot.add_axis(axis);
        let second = plot.add_axis(Axis::rail("y", AxisPlacement::Cartesian(AxisSide::Left)));

        assert_eq!(plot.axes()[0].id(), Some(first));
        assert_eq!(plot.axes()[1].id(), Some(second));
        assert_ne!(first, second);
    }

    #[test]
    fn handles_stay_unique_across_a_clear() {
        use crate::composition::{beside, Patch as CompPatch};
        let comp = beside(CompPatch::new("a"), CompPatch::new("b"));
        let mut plot = crate::plot::Plot::new(&comp, "a");

        let first = plot.add_axis(Axis::rail("x", AxisPlacement::Cartesian(AxisSide::Bottom)));
        plot.clear_axes();
        let after = plot.add_axis(Axis::rail("x", AxisPlacement::Cartesian(AxisSide::Bottom)));

        // `clear_axes` deliberately does not reset the counter, so a handle
        // the caller still holds never silently addresses a different axis.
        assert_ne!(first, after);
        assert_eq!(plot.axes()[0].id(), Some(after));
    }

    fn dpi_96() -> f64 {
        96.0
    }

    fn panel_400_300() -> Rect {
        Rect::new(50.0, 20.0, 450.0, 320.0)
    }

    // ── Axis spec ──

    #[test]
    fn axis_builders_round_trip_through_the_accessors() {
        let rail = Axis::rail("x", AxisPlacement::Cartesian(AxisSide::Bottom)).title("Time");
        assert_eq!(rail.scale_name(), Some("x"));
        assert_eq!(rail.placement(), AxisPlacement::Cartesian(AxisSide::Bottom));
        assert_eq!(rail.title_ref(), Some("Time"));

        let title_only = Axis::title_only("Depth", AxisPlacement::PolarAngular(PolarRing::Outer));
        assert_eq!(title_only.scale_name(), None);
        assert_eq!(title_only.title_ref(), Some("Depth"));
    }

    /// A theme whose root text element reads markdown, the way a host
    /// that wants rich chrome sets it.
    fn markdown_theme() -> Theme {
        let mut t = Theme::default();
        t.text.markdown = Some(true);
        t
    }

    /// A discrete x scale whose categories spell markdown.
    fn italic_labels() -> crate::plot::scale::Scale {
        scale::discrete([
            Value::String(std::sync::Arc::from("*a*")),
            Value::String(std::sync::Arc::from("*b*")),
        ])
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

    fn draw_axis(theme: &Theme) -> RecordingScene {
        let mut scene = RecordingScene::default();
        draw(
            &italic_labels(),
            &mut scene,
            Rect::new(50.0, 320.0, 450.0, 360.0),
            panel_400_300(),
            AxisSide::Bottom,
            dpi_96(),
            theme,
            &crate::image_registry::no_images(),
        );
        scene
    }

    /// The theme's root `markdown` reaches cartesian tick labels, so
    /// a category spelling markdown renders as styled text.
    #[test]
    fn markdown_reaches_cartesian_tick_labels() {
        let plain = glyph_count(&draw_axis(&Theme::default()));
        let md = glyph_count(&draw_axis(&markdown_theme()));
        assert_eq!(
            plain - md,
            4,
            "two italic labels drop two asterisks each (plain {plain}, markdown {md})"
        );
    }

    /// The rail reserves what it draws: a markdown label whose markers
    /// vanish needs less room than the same string drawn literally.
    #[test]
    fn a_markdown_axis_reserves_the_width_it_draws() {
        let s = italic_labels();
        let plain = measure(
            &s,
            AxisSide::Left,
            dpi_96(),
            &Theme::default(),
            &crate::image_registry::no_images(),
        );
        let md = measure(
            &s,
            AxisSide::Left,
            dpi_96(),
            &markdown_theme(),
            &crate::image_registry::no_images(),
        );
        let width = |m: &dyn Measure| match m.width_hint(dpi_96()) {
            WidthHint::Min(w) => w,
            WidthHint::NeedsHeight { seed } => seed,
        };
        assert!(
            width(md.as_ref()) < width(plain.as_ref()),
            "markdown labels lose their markers, so the rail narrows ({} → {})",
            width(plain.as_ref()),
            width(md.as_ref())
        );
    }

    /// A theme whose x-axis labels draw inside the panel.
    fn inside_label_theme(tick_length_pt: f64) -> Theme {
        let mut t = Theme::default();
        t.plot.axis.by_channel_side[0][0].label_location =
            Some(crate::plot::theme::TitleLocation::Inside);
        t.plot.axis.by_channel_side[0][0].tick_length =
            Some(crate::plot::theme::Length::Abs(tick_length_pt));
        // Minors draw at their own signed length — pin them to the
        // majors' direction so the scenario is fully inward.
        t.plot.axis.by_channel_side[0][0].tick_length_minor =
            Some(crate::plot::theme::Length::Abs(tick_length_pt * 0.5));
        t
    }

    /// An inside label rail reserves only the outward tick extent —
    /// the labels themselves draw over the panel.
    #[test]
    fn inside_labels_reserve_only_the_outward_tick_extent() {
        let s = scale::continuous(0.0..=100.0);
        let dpi = dpi_96();
        let outward = measure(
            &s,
            AxisSide::Bottom,
            dpi,
            &inside_label_theme(2.75),
            &crate::image_registry::no_images(),
        );
        let inward = measure(
            &s,
            AxisSide::Bottom,
            dpi,
            &inside_label_theme(-2.75),
            &crate::image_registry::no_images(),
        );
        let outside = measure(
            &s,
            AxisSide::Bottom,
            dpi,
            &Theme::default(),
            &crate::image_registry::no_images(),
        );

        let h_outward = outward.height_at(400.0, dpi);
        let h_inward = inward.height_at(400.0, dpi);
        let h_outside = outside.height_at(400.0, dpi);

        // Positive (outward) ticks still need their slot; inward ticks
        // draw over the panel and leave nothing to reserve.
        assert!(h_outward > 0.0, "outward ticks still reserve their length");
        assert_eq!(
            h_inward, 0.0,
            "inward ticks + inside labels reserve nothing"
        );
        assert!(
            h_outward < h_outside,
            "dropping the label rail shrinks the reservation ({h_outward} vs {h_outside})"
        );
    }

    /// Blanked tick text draws nothing, so the reservation collapses
    /// to the outward tick extent — no label rail, no label gap.
    #[test]
    fn blank_labels_reserve_only_the_tick_extent() {
        let s = scale::continuous(0.0..=100.0);
        let dpi = dpi_96();
        let mut t = Theme::default();
        t.plot.axis.by_channel_side[0][0].text = crate::plot::theme::Element::Blank;
        let h = measure(
            &s,
            AxisSide::Bottom,
            dpi,
            &t,
            &crate::image_registry::no_images(),
        )
        .height_at(400.0, dpi);
        let tick_px = crate::plot::theme::DEFAULT_TICK_LENGTH_PT * dpi / 72.0;
        assert!(
            (h - tick_px).abs() < 1e-9,
            "blank text reserves just the outward tick ({h} vs {tick_px})"
        );
    }

    /// Minor ticks draw at their own signed length, so the longer
    /// tier drives the reservation — a minor longer than its major
    /// needs its own extent reserved.
    #[test]
    fn longer_minors_reserve_their_own_extent() {
        let s = scale::continuous(0.0..=100.0);
        let dpi = dpi_96();
        let mut t = Theme::default();
        let ax = &mut t.plot.axis.by_channel_side[0][0];
        // Blank the labels to isolate the tick term.
        ax.text = crate::plot::theme::Element::Blank;
        ax.tick_length_minor = Some(crate::plot::theme::Length::Abs(9.0));
        let h = measure(
            &s,
            AxisSide::Bottom,
            dpi,
            &t,
            &crate::image_registry::no_images(),
        )
        .height_at(400.0, dpi);
        let minor_px = 9.0 * dpi / 72.0;
        assert!(
            (h - minor_px).abs() < 1e-9,
            "the longer minor drives the reservation ({h} vs {minor_px})"
        );
    }

    /// The title inset is always at least the title gap, and grows by
    /// whatever chrome the axis draws inside: inward ticks, then the
    /// label rail when labels flip in too.
    #[test]
    fn inside_title_inset_tracks_the_label_rail() {
        let s = scale::continuous(0.0..=100.0);
        let dpi = dpi_96();
        let title_gap_px = crate::plot::chrome::linear_axis::TITLE_GAP_PT * dpi / 72.0;
        let outside = inside_title_inset(
            &s,
            AxisSide::Bottom,
            dpi,
            &Theme::default(),
            &crate::image_registry::no_images(),
        );
        assert!(
            (outside - title_gap_px).abs() < 0.01,
            "outside labels: just the title gap ({outside})"
        );

        let inside = inside_title_inset(
            &s,
            AxisSide::Bottom,
            dpi,
            &inside_label_theme(-2.75),
            &crate::image_registry::no_images(),
        );
        assert!(
            inside > outside + title_gap_px,
            "an inside rail (inward tick + gap + labels) pushes the title well past the gap ({inside})"
        );

        let mut blank_text = inside_label_theme(-2.75);
        blank_text.plot.axis.by_channel_side[0][0].text = crate::plot::theme::Element::Blank;
        let blanked = inside_title_inset(
            &s,
            AxisSide::Bottom,
            dpi,
            &blank_text,
            &crate::image_registry::no_images(),
        );
        assert!(
            (blanked - 2.0 * title_gap_px).abs() < 0.01,
            "blank labels: inward tick + title gap ({blanked})"
        );
    }

    // ── axis_measure ──

    #[test]
    fn bottom_axis_measure_reports_chrome_height() {
        let s = scale::continuous(0.0..=100.0);
        let theme = Theme::default();
        let m = measure(
            &s,
            AxisSide::Bottom,
            dpi_96(),
            &theme,
            &crate::image_registry::no_images(),
        );
        // Bottom axis: width contribution = 0, height = tick + gap + label_h.
        assert_eq!(m.width_hint(dpi_96()), WidthHint::Min(0.0));
        let h = m.height_at(400.0, dpi_96());
        assert!(h > 0.0, "axis height should be positive");
        // Sanity: at least the tick length in px.
        assert!(h >= 1.0);
    }

    #[test]
    fn left_axis_measure_reports_chrome_width() {
        let s = scale::continuous(0.0..=100.0);
        let theme = Theme::default();
        let m = measure(
            &s,
            AxisSide::Left,
            dpi_96(),
            &theme,
            &crate::image_registry::no_images(),
        );
        let w = match m.width_hint(dpi_96()) {
            WidthHint::Min(w) => w,
            WidthHint::NeedsHeight { seed } => seed,
        };
        assert!(w > 0.0, "axis width should be positive");
        // Left axis row contribution is zero (height is panel-driven).
        assert_eq!(m.height_at(w, dpi_96()), 0.0);
    }

    #[test]
    fn axis_chrome_grows_with_longer_labels() {
        // A scale whose labels are wider (8-digit numbers) should
        // produce a wider Left axis.
        let s_short = scale::continuous(0.0..=10.0);
        let s_long = scale::continuous(0.0..=100_000_000.0);
        let theme = Theme::default();
        let m_short = measure(
            &s_short,
            AxisSide::Left,
            dpi_96(),
            &theme,
            &crate::image_registry::no_images(),
        );
        let m_long = measure(
            &s_long,
            AxisSide::Left,
            dpi_96(),
            &theme,
            &crate::image_registry::no_images(),
        );
        let w_short = match m_short.width_hint(dpi_96()) {
            WidthHint::Min(w) => w,
            WidthHint::NeedsHeight { seed } => seed,
        };
        let w_long = match m_long.width_hint(dpi_96()) {
            WidthHint::Min(w) => w,
            WidthHint::NeedsHeight { seed } => seed,
        };
        assert!(
            w_long > w_short,
            "longer labels should grow the axis: short={w_short}, long={w_long}"
        );
    }

    // ── draw_axis op-emission ──

    fn count_strokes_and_glyph_runs(scene: &RecordingScene) -> (usize, usize) {
        let mut strokes = 0usize;
        let mut glyphs = 0usize;
        for op in &scene.ops {
            match op {
                Op::Stroke { .. } => strokes += 1,
                Op::DrawGlyphs(_) => glyphs += 1,
                _ => {}
            }
        }
        (strokes, glyphs)
    }

    #[test]
    fn bottom_axis_draws_ticks_and_labels() {
        let s = scale::continuous(0.0..=10.0);
        let panel = panel_400_300();
        // Place the slot directly below the panel — height = chrome.
        let theme = Theme::default();
        let m = measure(
            &s,
            AxisSide::Bottom,
            dpi_96(),
            &theme,
            &crate::image_registry::no_images(),
        );
        let chrome_h = m.height_at(panel.x1 - panel.x0, dpi_96());
        let slot = Rect::new(panel.x0, panel.y1, panel.x1, panel.y1 + chrome_h);

        let mut scene = RecordingScene::default();
        draw(
            &s,
            &mut scene,
            slot,
            panel,
            AxisSide::Bottom,
            dpi_96(),
            &Theme::default(),
            &crate::image_registry::no_images(),
        );

        let (strokes, glyphs) = count_strokes_and_glyph_runs(&scene);
        let breaks = s.breaks(DEFAULT_BREAK_COUNT);
        let minors = s.minor_breaks(DEFAULT_BREAK_COUNT);
        let n_majors = breaks.iter().filter(|v| !matches!(v, Value::Null)).count();
        let n_minors = minors.iter().filter(|v| !matches!(v, Value::Null)).count();
        // Default theme has `axis.line = Blank` (ggplot2 theme_gray
        // style), so the baseline contributes no stroke — only ticks.
        let expected_strokes = n_majors + n_minors;
        assert_eq!(
            strokes, expected_strokes,
            "expected {expected_strokes} strokes ({n_majors} majors + {n_minors} minors, no baseline); got {strokes}"
        );
        assert!(
            glyphs >= n_majors,
            "expected at least one glyph-run per major label"
        );
    }

    #[test]
    fn left_axis_draws_ticks_and_labels() {
        let s = scale::continuous(0.0..=1.0);
        let panel = panel_400_300();
        let theme = Theme::default();
        let m = measure(
            &s,
            AxisSide::Left,
            dpi_96(),
            &theme,
            &crate::image_registry::no_images(),
        );
        let chrome_w = match m.width_hint(dpi_96()) {
            WidthHint::Min(w) => w,
            WidthHint::NeedsHeight { seed } => seed,
        };
        let slot = Rect::new(panel.x0 - chrome_w, panel.y0, panel.x0, panel.y1);

        let mut scene = RecordingScene::default();
        draw(
            &s,
            &mut scene,
            slot,
            panel,
            AxisSide::Left,
            dpi_96(),
            &Theme::default(),
            &crate::image_registry::no_images(),
        );

        let (strokes, glyphs) = count_strokes_and_glyph_runs(&scene);
        let breaks = s.breaks(DEFAULT_BREAK_COUNT);
        let minors = s.minor_breaks(DEFAULT_BREAK_COUNT);
        let n_majors = breaks.iter().filter(|v| !matches!(v, Value::Null)).count();
        let n_minors = minors.iter().filter(|v| !matches!(v, Value::Null)).count();
        let expected_strokes = n_majors + n_minors;
        assert_eq!(strokes, expected_strokes);
        assert!(glyphs >= n_majors);
    }

    #[test]
    fn binned_axis_ticks_sit_on_their_own_bin_edges() {
        use crate::geometry::Shape as _;

        let edges = vec![2500.0, 3500.0, 4500.0, 5500.0, 6500.0];
        let s = scale::binned(2500.0..=6500.0, edges.clone());
        let panel = panel_400_300();
        let theme = Theme::default();
        let m = measure(
            &s,
            AxisSide::Bottom,
            dpi_96(),
            &theme,
            &crate::image_registry::no_images(),
        );
        let chrome_h = m.height_at(panel.x1 - panel.x0, dpi_96());
        let slot = Rect::new(panel.x0, panel.y1, panel.x1, panel.y1 + chrome_h);

        let mut scene = RecordingScene::default();
        draw(
            &s,
            &mut scene,
            slot,
            panel,
            AxisSide::Bottom,
            dpi_96(),
            &theme,
            &crate::image_registry::no_images(),
        );

        let tick_xs: Vec<f64> = scene
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Stroke { path, .. } => Some(path.bounding_box().center().x),
                _ => None,
            })
            .collect();
        let panel_w = panel.x1 - panel.x0;
        let expected: Vec<f64> = edges
            .iter()
            .map(|e| panel.x0 + (e - 2500.0) / 4000.0 * panel_w)
            .collect();
        assert_eq!(tick_xs.len(), expected.len(), "one tick per bin edge");
        for (got, want) in tick_xs.iter().zip(&expected) {
            assert!(
                (got - want).abs() < 1e-6,
                "tick at {got}, expected {want} (ticks: {tick_xs:?})"
            );
        }
    }

    #[test]
    fn draw_axis_with_no_breaks_is_silent() {
        // Identity scale produces no breaks → no draws.
        let s = scale::identity();
        let panel = panel_400_300();
        let slot = Rect::new(panel.x0, panel.y1, panel.x1, panel.y1 + 30.0);

        let mut scene = RecordingScene::default();
        draw(
            &s,
            &mut scene,
            slot,
            panel,
            AxisSide::Bottom,
            dpi_96(),
            &Theme::default(),
            &crate::image_registry::no_images(),
        );
        // `draw_ops` rather than `ops`: the assertion is about what got
        // drawn, and pushing a pick scope changes the op list without
        // changing the picture.
        assert_eq!(
            scene.draw_ops().count(),
            0,
            "expected nothing drawn for empty breaks; got {:?}",
            scene.ops
        );
    }

    #[test]
    fn draw_axis_with_degenerate_panel_is_silent() {
        let s = scale::continuous(0.0..=10.0);
        // Zero-area panel.
        let panel = Rect::new(0.0, 0.0, 0.0, 0.0);
        let slot = Rect::new(0.0, 0.0, 10.0, 10.0);
        let mut scene = RecordingScene::default();
        draw(
            &s,
            &mut scene,
            slot,
            panel,
            AxisSide::Bottom,
            dpi_96(),
            &Theme::default(),
            &crate::image_registry::no_images(),
        );
        assert!(scene.ops.is_empty());
    }
}
