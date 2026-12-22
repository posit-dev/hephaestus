//! Text rendering shared by every chrome slot.
//!
//! Axes, legends, strips and the plot-level title band all need the
//! same three things: turn a themed [`TextElement`] into a shaped
//! style, reserve a layout cell whose measure includes the element's
//! margin, and draw the run inside a rect honoring alignment,
//! rotation, wrapping and the optional outline pass.
//!
//! Both the plain and markdown paths live here, so a slot opts into
//! rich text by setting `markdown` on its element rather than by
//! calling a different function.
//!
//! [`TextElement`]: crate::plot::theme::TextElement

use crate::geometry::Rect;
use crate::layout::Cell;
use crate::scales::chrome::AxisSide;
use crate::scene::SceneBuilder;

/// Build a chrome text cell whose measure includes both the shaped
/// run **and** the element's margin. The slot the layout solver
/// reserves is therefore sized to text + margin; the draw helper
/// then insets back to position the text inside. `editable` shapes a
/// markdown slot the way an in-place editor needs it (see
/// [`label_rich_run`]), so the reservation matches the editing draw.
pub(crate) fn text_cell_for_element(
    s: &str,
    el: &crate::plot::theme::TextElement,
    parent_pt: f64,
    dpi: f64,
    theme: &crate::plot::theme::Theme,
    images: &std::sync::Arc<crate::image_registry::ImageRegistry>,
    editable: bool,
) -> Cell {
    use crate::plot::theme::text_concrete_defaults;
    let style = text_style_from(
        el,
        parent_pt,
        crate::plot::theme::LengthAnchors::from_theme(theme),
    );
    // A `Degrees` angle rotates the drawn block inside its band
    // (`draw_text_element_in_rect`), so the band reserves the rotated
    // bounding box rather than the flat run's. `Along` / `Across`
    // resolve flat here — these slots have no baseline context.
    let angle = el
        .angle
        .or(text_concrete_defaults().angle)
        .expect("text_concrete_defaults sets angle");
    let run: Box<dyn crate::layout::Measure> = match angle {
        crate::plot::theme::Rotation::Degrees(d) if d.abs() > 1e-9 => {
            let theta = (d as f64).to_radians();
            let (sin, cos) = (theta.sin().abs(), theta.cos().abs());
            // Natural dims from the concrete run — the boxed
            // `Measure` doesn't expose them.
            let (w, h) = if matches!(el.markdown, Some(true)) {
                let color = el
                    .color
                    .clone()
                    .or_else(|| text_concrete_defaults().color.clone())
                    .expect("color default");
                let rich = label_rich_run(
                    s,
                    &style,
                    color.resolve(&theme.palette),
                    &theme.rich_text,
                    &theme.palette,
                    dpi,
                    images,
                    editable,
                );
                (rich.natural_width(), rich.natural_height())
            } else {
                let plain = crate::text::TextRun::new(s, &style, dpi);
                (plain.natural_width(), plain.natural_height())
            };
            Box::new(RotatedBlockMeasure {
                rot_h: w * sin + h * cos,
            })
        }
        _ => measure_for_element(s, el, &style, dpi, theme, images, editable),
    };
    let margin = el
        .margin
        .or(text_concrete_defaults().margin)
        .expect("text_concrete_defaults sets margin");
    let (mt, mr, mb, ml) = margin.resolve(
        parent_pt,
        crate::plot::theme::LengthAnchors::from_theme(theme),
    );
    let pt_to_px = dpi / 72.0;
    let margins_px = (mt * pt_to_px, mr * pt_to_px, mb * pt_to_px, ml * pt_to_px);
    if margins_px.0 == 0.0 && margins_px.1 == 0.0 && margins_px.2 == 0.0 && margins_px.3 == 0.0 {
        Cell::measured_boxed(run)
    } else {
        Cell::measured(crate::text::WithMargin::new(run, margins_px))
    }
}

/// Measure for a text band whose content draws rotated: the band's
/// thickness is the rotated block's bounding-box height. Width is
/// solver-given (these bands span a full track), so the measure
/// constrains nothing horizontally.
struct RotatedBlockMeasure {
    rot_h: f64,
}

impl crate::layout::Measure for RotatedBlockMeasure {
    fn width_hint(&self, _dpi: f64) -> crate::layout::WidthHint {
        crate::layout::WidthHint::Min(0.0)
    }

    fn height_at(&self, _width: f64, _dpi: f64) -> f64 {
        self.rot_h
    }

    fn width_at(&self, _height: f64, _dpi: f64) -> f64 {
        0.0
    }
}

/// Shape `s` the same way the draw pass will, so a slot measures at
/// the size it renders at. A markdown slot measures through
/// [`crate::text::rich::RichTextRun`] — shaped for editing when
/// `editable` is set, see [`label_rich_run`] — and anything else
/// through [`crate::text::TextRun`].
pub(crate) fn measure_for_element(
    s: &str,
    el: &crate::plot::theme::TextElement,
    style: &crate::text::TextStyle,
    dpi: f64,
    theme: &crate::plot::theme::Theme,
    images: &std::sync::Arc<crate::image_registry::ImageRegistry>,
    editable: bool,
) -> Box<dyn crate::layout::Measure> {
    use crate::plot::theme::text_concrete_defaults;
    if matches!(el.markdown, Some(true)) {
        let color = el
            .color
            .clone()
            .or_else(|| text_concrete_defaults().color.clone())
            .expect("color default");
        return Box::new(label_rich_run(
            s,
            style,
            color.resolve(&theme.palette),
            &theme.rich_text,
            &theme.palette,
            dpi,
            images,
            editable,
        ));
    }
    Box::new(crate::text::TextRun::new(s, style, dpi))
}

/// Shape a wrapping chrome label's markdown at natural width. With
/// `editable` set the run is built for in-place editing
/// ([`crate::text::rich::RichTextRun::new_editable`]): trailing blank
/// lines keep their empty paragraphs, so a line the typist just opened
/// is reserved and holds the caret. Off, it is the ordinary display
/// run, which is what every label pays for outside an editing session.
#[allow(clippy::too_many_arguments)]
pub(crate) fn label_rich_run(
    text: &str,
    style: &crate::text::TextStyle,
    fill: crate::color::Color,
    sheet: &crate::text::rich::RichTextStyleSheet,
    palette: &crate::plot::theme::Palette,
    dpi: f64,
    images: &crate::image_registry::ImageRegistry,
    editable: bool,
) -> crate::text::rich::RichTextRun {
    use crate::text::rich::{RichTextRun, RichTextWidth};
    if editable {
        RichTextRun::new_editable(
            text,
            style,
            fill,
            None,
            sheet,
            palette,
            None,
            dpi,
            RichTextWidth::Natural,
            images,
        )
    } else {
        RichTextRun::new_with_images(text, style, fill, sheet, palette, dpi, images)
    }
}

/// Convert a theme [`TextElement`](crate::plot::theme::TextElement)
/// into a shaper-facing [`crate::text::TextStyle`]. Resolves
/// `size_pt` against `parent_pt` (typically the root text size) and
/// translates every `FontSpec` axis into the matching `TextStyle`
/// field: family chain (named + generic fallbacks), weight, width,
/// style (italic / oblique angle), OpenType feature toggles, and
/// variable-font axis assignments. Empty / `None` `FontSpec` fields
/// leave the corresponding `TextStyle` field at its default.
pub(crate) fn text_style_from(
    el: &crate::plot::theme::TextElement,
    parent_pt: f64,
    anchors: crate::plot::theme::LengthAnchors,
) -> crate::text::TextStyle {
    use crate::plot::theme::{text_concrete_defaults, Length};
    use crate::text::LineHeight;
    let defaults = text_concrete_defaults();
    let size_len = el.size_pt.or(defaults.size_pt).expect("size_pt default");
    let size = size_len.resolve(parent_pt, anchors) as f32;
    let mut style = crate::text::TextStyle::new(size);
    // Line height: `Length::Rel(m)` → font-size multiplier; `Abs(pt)`
    // → absolute pt. Preserves the resolved-vs-relative semantics
    // across DPI changes.
    let lineheight = el
        .lineheight
        .or(defaults.lineheight)
        .expect("lineheight default");
    style = style.line_height(match lineheight {
        Length::Rel(mult) => LineHeight::Mult(mult as f32),
        Length::Abs(pt) => LineHeight::Absolute(pt as f32),
        // An anchored lineheight is a fixed pt value at draw time,
        // not a multiple of the shaped size.
        Length::Anchored(a, m) => LineHeight::Absolute((anchors.get(a) * m) as f32),
    });
    let tracking = el.tracking.or(defaults.tracking).expect("tracking default");
    // The shaper takes 1/1000 em: `Rel(m)` is m em already, and an
    // absolute pt value becomes the fraction of this size that it is.
    let tracking_per_mille = match tracking {
        Length::Rel(mult) => mult * 1000.0,
        Length::Abs(pt) if size > 0.0 => pt / size as f64 * 1000.0,
        Length::Abs(_) => 0.0,
        Length::Anchored(a, m) if size > 0.0 => anchors.get(a) * m / size as f64 * 1000.0,
        Length::Anchored(..) => 0.0,
    };
    style = style.tracking(tracking_per_mille as f32);
    let underline = el
        .underline
        .or(defaults.underline)
        .expect("underline default");
    style = style.underline(underline);
    let strikethrough = el
        .strikethrough
        .or(defaults.strikethrough)
        .expect("strikethrough default");
    style = style.strikethrough(strikethrough);
    crate::plot::theme::apply_font_spec(style, &el.font)
}

/// A resolved per-glyph outline for chrome text — palette and dpi
/// already applied, ready for [`crate::text::draw_text_outline`].
#[derive(Debug, Clone)]
pub(crate) struct TextOutline {
    /// Brush the outline pass paints with.
    pub brush: crate::brush::Brush,
    /// Glyph outline pen, width in device pixels.
    pub stroke: crate::stroke::Stroke,
}

/// Resolve a [`TextElement`](crate::plot::theme::TextElement)'s outline
/// fields into a concrete brush + pen. `None` when `text_stroke` names
/// no color or the width resolves to a non-positive pixel count — in
/// both cases the caller emits no outline pass.
///
/// `text_linewidth_pt` resolves against
/// [`DEFAULT_LINEWIDTH_PT`](crate::plot::theme::DEFAULT_LINEWIDTH_PT),
/// so no text-size parent needs threading here.
pub(crate) fn text_outline_from(
    el: &crate::plot::theme::TextElement,
    palette: &crate::plot::theme::Palette,
    dpi: f64,
    anchors: crate::plot::theme::LengthAnchors,
) -> Option<TextOutline> {
    text_outline_from_impl(el, palette, None, dpi, anchors)
}

/// [`text_outline_from`] with the backdrop a
/// [`ThemeColor::Contrast`](crate::plot::theme::ThemeColor::Contrast)
/// stroke measures itself against — the fill behind the text, when the
/// caller knows it.
pub(crate) fn text_outline_from_against(
    el: &crate::plot::theme::TextElement,
    palette: &crate::plot::theme::Palette,
    bg: crate::color::Color,
    dpi: f64,
    anchors: crate::plot::theme::LengthAnchors,
) -> Option<TextOutline> {
    text_outline_from_impl(el, palette, Some(bg), dpi, anchors)
}

fn text_outline_from_impl(
    el: &crate::plot::theme::TextElement,
    palette: &crate::plot::theme::Palette,
    bg: Option<crate::color::Color>,
    dpi: f64,
    anchors: crate::plot::theme::LengthAnchors,
) -> Option<TextOutline> {
    let stroke_color = el.text_stroke.as_ref()?;
    let color = match bg {
        Some(bg) => stroke_color.resolve_against(palette, bg),
        None => stroke_color.resolve(palette),
    };
    let width_pt = el
        .text_linewidth_pt
        .or_else(|| crate::plot::theme::text_concrete_defaults().text_linewidth_pt)
        .expect("text_concrete_defaults sets text_linewidth_pt")
        .resolve(crate::plot::theme::DEFAULT_LINEWIDTH_PT, anchors);
    let width_px = width_pt * dpi / 72.0;
    if !width_px.is_finite() || width_px <= 0.0 {
        return None;
    }
    Some(TextOutline {
        brush: crate::brush::Brush::Solid(color),
        stroke: crate::stroke::Stroke::new(width_px),
    })
}

/// Emit the stroke-only glyph pass for `run` when `outline` is present.
///
/// Call immediately before the matching [`crate::text::draw_text`] with
/// identical `x`, `y` and `transform` so the outline registers behind
/// the fill. The fill pass owns picking, so this pass records
/// [`PickId::Skip`](crate::pick::PickId::Skip).
pub(crate) fn draw_text_outline_pass(
    scene: &mut dyn SceneBuilder,
    outline: Option<&TextOutline>,
    run: &crate::text::TextRun,
    x: f64,
    y: f64,
    transform: crate::geometry::Affine,
) {
    if let Some(o) = outline {
        crate::text::draw_text_outline(
            scene,
            run,
            x,
            y,
            &o.brush,
            &o.stroke,
            transform,
            crate::pick::PickId::Skip,
        );
    }
}

// ─── Unwrapped chrome labels ────────────────────────────────────────────────
//
// Break labels, legend titles and polar labels all shape at natural
// width and never re-break, so they share one shaped-run type and one
// cross-frame memo. Slots that *do* wrap (the title band, axis titles,
// strip labels) go through `draw_text_element_in_rect` instead.

thread_local! {
    /// Shaped rich runs for unwrapped chrome labels, held across
    /// frames.
    ///
    /// Thread-local rather than owned by a `Plot` because chrome is
    /// drawn through free functions whose signatures are public API;
    /// the alternative is threading a cache reference into every one
    /// of them. `RichKey` covers everything that decides what a run
    /// looks like, so sharing one cache between plots on a thread
    /// only lets them dedupe labels they have in common. Rendering is
    /// single-threaded by design, which is what keeps `Rc` sound here.
    static CHROME_RICH_CACHE: crate::text::rich::RichShapeCache =
        crate::text::rich::RichShapeCache::new();
}

/// The markdown context one chrome text slot shapes through.
///
/// Resolved once per slot rather than once per label: every run a
/// slot shapes then shares a single sheet `Arc`, which is the
/// identity [`crate::text::rich::RichShapeCache`] keys on. Rebuilding
/// it per label would miss the cache every time.
#[derive(Clone)]
pub(crate) struct RichChrome {
    /// Sheet the slot's spans resolve through — the theme's, or a
    /// derivative carrying the element's outline on its `base`.
    pub(crate) sheet: std::sync::Arc<crate::text::rich::RichTextStyleSheet>,
    /// Palette the sheet's `ThemeColor` references resolve against —
    /// the interned handle, so cloning the context and keying a run
    /// against it never copies the palette's named colors.
    pub(crate) palette: std::sync::Arc<crate::plot::theme::Palette>,
    /// Fill the base style paints with.
    pub(crate) fill: crate::color::Color,
    /// The backdrop `fill` was measured against, handed to the shaper
    /// so stylesheet spans carrying a `ThemeColor::Contrast` measure
    /// against the same color. Part of the cache key.
    pub(crate) backdrop: Option<crate::color::Color>,
    /// The element's color before resolution: backgrounded spans and
    /// blocks without a `color` of their own re-resolve it against
    /// their own backdrop. Part of the cache key.
    pub(crate) base_color: Option<agalma::palette::ThemeColor>,
    /// Register the slot's image tags resolve against. Shared rather
    /// than borrowed so a resolved context can be stored — an axis
    /// keeps one for the whole of its draw.
    pub(crate) images: std::sync::Arc<crate::image_registry::ImageRegistry>,
}

/// The markdown context for `el`, or `None` when the element leaves
/// `markdown` off — in which case the slot shapes plain text and
/// keeps its separate [`TextOutline`] pass.
///
/// An element carrying `text_stroke` gets a derived sheet with the
/// outline folded onto `base`, since the rich pipeline paints glyph
/// outlines from the sheet rather than from a second pass. Per-span
/// `text_stroke` in the sheet still wins.
pub(crate) fn rich_chrome_for(
    el: &crate::plot::theme::TextElement,
    theme: &crate::plot::theme::Theme,
    dpi: f64,
    images: &std::sync::Arc<crate::image_registry::ImageRegistry>,
) -> Option<RichChrome> {
    rich_chrome_for_impl(el, theme, None, dpi, images)
}

/// [`rich_chrome_for`] with the backdrop a
/// [`ThemeColor::Contrast`](agalma::palette::ThemeColor::Contrast)
/// fill, outline, or stylesheet span measures itself against — the
/// fill behind the text, when the caller knows it.
pub(crate) fn rich_chrome_for_against(
    el: &crate::plot::theme::TextElement,
    theme: &crate::plot::theme::Theme,
    bg: crate::color::Color,
    dpi: f64,
    images: &std::sync::Arc<crate::image_registry::ImageRegistry>,
) -> Option<RichChrome> {
    rich_chrome_for_impl(el, theme, Some(bg), dpi, images)
}

fn rich_chrome_for_impl(
    el: &crate::plot::theme::TextElement,
    theme: &crate::plot::theme::Theme,
    bg: Option<crate::color::Color>,
    dpi: f64,
    images: &std::sync::Arc<crate::image_registry::ImageRegistry>,
) -> Option<RichChrome> {
    use crate::plot::theme::text_concrete_defaults;
    if !matches!(el.markdown, Some(true)) {
        return None;
    }
    let color_tc = el
        .color
        .clone()
        .or_else(|| text_concrete_defaults().color.clone())
        .expect("text_concrete_defaults sets color");
    let anchors = crate::plot::theme::LengthAnchors::from_theme(theme);
    let fill = match bg {
        Some(bg) => color_tc.resolve_against(&theme.palette, bg),
        None => color_tc.resolve(&theme.palette),
    };
    let outline = match bg {
        Some(bg) => text_outline_from_against(el, &theme.palette, bg, dpi, anchors),
        None => text_outline_from(el, &theme.palette, dpi, anchors),
    };
    let sheet = match (&el.text_stroke, outline) {
        (Some(stroke_color), Some(o)) => {
            let mut s = (*theme.rich_text).clone();
            let base = s.get("base").cloned().unwrap_or_default();
            s.set(
                "base",
                crate::text::rich::StyleDelta {
                    text_stroke: Some(stroke_color.clone()),
                    text_stroke_width: Some(crate::text::rich::pt(o.stroke.width * 72.0 / dpi)),
                    ..base
                },
            );
            std::sync::Arc::new(s)
        }
        _ => std::sync::Arc::clone(&theme.rich_text),
    };
    Some(RichChrome {
        sheet,
        palette: crate::text::rich::RichKey::shared_palette(&theme.palette),
        fill,
        backdrop: bg,
        base_color: Some(color_tc),
        images: std::sync::Arc::clone(images),
    })
}

/// A chrome label shaped at its natural width, through whichever
/// pipeline its slot opted into.
///
/// Measure and draw both hold one of these, so a slot can't reserve a
/// box shaped one way and paint one shaped the other.
// The plain variant is the wider one and the one on the default
// path; boxing it to even the two out would put an allocation on
// every chrome label a figure without markdown draws.
#[allow(clippy::large_enum_variant)]
pub(crate) enum ChromeRun {
    /// Plain shaping — the label's markers render literally.
    Plain(crate::text::TextRun),
    /// Marquee-flavoured markdown, memoized across frames.
    Rich(std::rc::Rc<crate::text::rich::RichTextRun>),
}

/// The shaped rich run for `text` at `width`, memoized through the
/// chrome cache. Width is part of the cache key, and a `Fixed(w)`
/// entry is broken at `w` with `align` in the build closure, so a
/// cached run is only ever broken at its keyed width — callers must
/// not `set_max_width` the returned run to any other width.
///
/// `editable` shapes the run for an in-place editor
/// ([`crate::text::rich::RichTextRun::new_editable`]) and bypasses the
/// cache, whose key has no room for the distinction: an editing run
/// must neither be served a display run nor be served to a display.
pub(crate) fn chrome_rich_run(
    text: &str,
    style: &crate::text::TextStyle,
    rc: &RichChrome,
    dpi: f64,
    width: crate::text::rich::RichTextWidth,
    align: agalma::style::HAlign,
    editable: bool,
) -> std::rc::Rc<crate::text::rich::RichTextRun> {
    use crate::text::rich::RichKey;
    if editable {
        return std::rc::Rc::new(shape_chrome_rich(text, style, rc, dpi, width, align, true));
    }
    let key = RichKey::new(
        text,
        style,
        rc.fill,
        rc.backdrop,
        rc.base_color.clone(),
        &rc.sheet,
        &rc.palette,
        dpi,
        width,
        align,
        &rc.images,
    );
    CHROME_RICH_CACHE.with(|cache| {
        cache.get_or_shape(key, || {
            shape_chrome_rich(text, style, rc, dpi, width, align, false)
        })
    })
}

/// Shape `text` through `rc` and break it at `width` — the uncached
/// body of [`chrome_rich_run`].
fn shape_chrome_rich(
    text: &str,
    style: &crate::text::TextStyle,
    rc: &RichChrome,
    dpi: f64,
    width: crate::text::rich::RichTextWidth,
    align: agalma::style::HAlign,
    editable: bool,
) -> crate::text::rich::RichTextRun {
    use crate::text::rich::{RichTextRun, RichTextWidth};
    let build = if editable {
        RichTextRun::new_editable
    } else {
        RichTextRun::new_with_backdrop
    };
    let run = build(
        text,
        style,
        rc.fill,
        rc.base_color.clone(),
        &rc.sheet,
        &rc.palette,
        rc.backdrop,
        dpi,
        RichTextWidth::Natural,
        &rc.images,
    );
    if let RichTextWidth::Fixed(w) = width {
        run.set_max_width(w, align);
    }
    run
}

impl ChromeRun {
    /// Shape `text` unwrapped. `rich` opts the label into markdown;
    /// `None` shapes plain text.
    pub(crate) fn shape(
        text: &str,
        style: &crate::text::TextStyle,
        dpi: f64,
        rich: Option<&RichChrome>,
    ) -> Self {
        use crate::text::rich::{RichKey, RichTextRun, RichTextWidth};
        let Some(rc) = rich else {
            let run = crate::text::TextRun::new(text, style, dpi);
            let _ = run.set_max_width(f32::INFINITY, crate::plot::theme::HAlign::Start);
            return ChromeRun::Plain(run);
        };
        let key = RichKey::new(
            text,
            style,
            rc.fill,
            rc.backdrop,
            rc.base_color.clone(),
            &rc.sheet,
            &rc.palette,
            dpi,
            RichTextWidth::Natural,
            crate::plot::theme::HAlign::Start,
            &rc.images,
        );
        let run = CHROME_RICH_CACHE.with(|cache| {
            cache.get_or_shape(key, || {
                RichTextRun::new_with_backdrop(
                    text,
                    style,
                    rc.fill,
                    rc.base_color.clone(),
                    &rc.sheet,
                    &rc.palette,
                    rc.backdrop,
                    dpi,
                    RichTextWidth::Natural,
                    &rc.images,
                )
            })
        });
        ChromeRun::Rich(run)
    }

    /// Natural single-line width in pixels — what the label actually
    /// draws, and what an unwrapped slot reserves.
    pub(crate) fn width(&self) -> f64 {
        match self {
            ChromeRun::Plain(r) => r.natural_width(),
            ChromeRun::Rich(r) => r.natural_width(),
        }
    }

    /// Full line-box height in pixels, half-leading included.
    pub(crate) fn line_box_height(&self) -> f64 {
        match self {
            ChromeRun::Plain(r) => r.natural_height(),
            ChromeRun::Rich(r) => r.natural_height(),
        }
    }

    /// Height of the visible band — ascender top to descender bottom.
    pub(crate) fn inked_height(&self) -> f64 {
        match self {
            ChromeRun::Plain(r) => r.inked_height(),
            ChromeRun::Rich(r) => r.inked_height(),
        }
    }

    /// Offset from the run's top edge to its visible top.
    pub(crate) fn ink_top_offset(&self) -> f64 {
        match self {
            ChromeRun::Plain(r) => r.first_line_ascender_offset(),
            ChromeRun::Rich(r) => r.ink_top_offset(),
        }
    }

    /// Offset from the run's top edge to the first line's baseline.
    pub(crate) fn baseline_offset(&self) -> f64 {
        match self {
            ChromeRun::Plain(r) => r.baseline_offset(),
            ChromeRun::Rich(r) => r.baseline_offset(),
        }
    }

    /// Cap-height of the run's first glyph run, in pixels.
    pub(crate) fn cap_height(&self) -> f64 {
        match self {
            ChromeRun::Plain(r) => r.cap_height(),
            ChromeRun::Rich(r) => r.cap_height(),
        }
    }

    /// Draw the label with its top-left at `(x, y)` in the frame
    /// `transform` establishes.
    ///
    /// `outline` applies to the plain path only — a markdown slot
    /// carries its outline on the sheet's `base` selector (see
    /// [`rich_chrome_for`]), so the rich pipeline has already emitted
    /// it by the time the glyphs paint.
    ///
    /// `filter` honors the theme element's filter (see
    /// [`ElementFilterCtx`]); the layer clips to the label's own bounds
    /// in the frame `transform` establishes, inflated by the effect's
    /// reach.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw(
        &self,
        scene: &mut dyn SceneBuilder,
        x: f64,
        y: f64,
        brush: &crate::brush::Brush,
        outline: Option<&TextOutline>,
        transform: crate::geometry::Affine,
        pick_id: crate::pick::PickId,
        filter: Option<&crate::plot::chrome::ElementFilterCtx>,
    ) {
        let Some(filter) = filter else {
            return self.draw_unfiltered(scene, x, y, brush, outline, transform, pick_id);
        };
        // The clip bounds the label's ink in scene space: its local box
        // carried corner-by-corner through the frame's transform.
        let local = Rect::new(x, y, x + self.width(), y + self.line_box_height());
        let corner = |px: f64, py: f64| transform * crate::geometry::Point::new(px, py);
        let mut bounds = Rect::from_points(corner(local.x0, local.y0), corner(local.x1, local.y1));
        bounds = bounds.union_pt(corner(local.x1, local.y0));
        bounds = bounds.union_pt(corner(local.x0, local.y1));
        filter.wrap(scene, bounds, |scene| {
            self.draw_unfiltered(scene, x, y, brush, outline, transform, pick_id);
        });
    }

    /// The label's draw with no filter handling — the body
    /// [`ChromeRun::draw`] wraps in a filter layer when given one.
    #[allow(clippy::too_many_arguments)]
    fn draw_unfiltered(
        &self,
        scene: &mut dyn SceneBuilder,
        x: f64,
        y: f64,
        brush: &crate::brush::Brush,
        outline: Option<&TextOutline>,
        transform: crate::geometry::Affine,
        pick_id: crate::pick::PickId,
    ) {
        match self {
            ChromeRun::Plain(run) => {
                draw_text_outline_pass(scene, outline, run, x, y, transform);
                crate::text::draw_text(scene, run, x, y, brush, transform, pick_id);
            }
            ChromeRun::Rich(run) => {
                use crate::text::rich::{
                    draw_rich_text, rich_text_to_device, HAnchor, RichAnchor, VAnchor,
                };
                let anchor = RichAnchor {
                    h: HAnchor::Left,
                    v: VAnchor::Top,
                };
                // Retain the placement so an in-place editor can find the
                // very layout on screen.
                scene.record_rich_label(run, rich_text_to_device(run, x, y, anchor, transform));
                draw_rich_text(scene, run, x, y, anchor, transform, pick_id);
            }
        }
    }
}

/// Resolve the effective [`TextElement`](crate::plot::theme::TextElement)
/// for an `Element<TextElement>` slot. `Blank` short-circuits to
/// `None`; otherwise the slot's sparse fields cascade onto `root`,
/// producing an owned `TextElement` whose `Some`-set fields reflect
/// the per-field merge of override → root.
///
/// Callers must still fall through to
/// [`text_concrete_defaults`](crate::plot::theme::text_concrete_defaults)
/// for any field left `None` (typically by passing the resolved
/// element to [`text_style_from`], which handles the fallback).
pub(crate) fn effective_text(
    slot: &crate::plot::theme::Element<crate::plot::theme::TextElement>,
    root: &crate::plot::theme::TextElement,
) -> Option<crate::plot::theme::TextElement> {
    match slot {
        crate::plot::theme::Element::Blank => None,
        crate::plot::theme::Element::Inherit => Some(root.clone()),
        crate::plot::theme::Element::Set(el) => Some(el.cascade(root)),
    }
}

/// Restyle a resolved text element as a placeholder — the ghost of the
/// label an empty slot would hold: greyed, italic and underlined, so a
/// stand-in never reads as real ink. The grey is a palette mix, so it
/// follows theme inversion. Works on the plain and the markdown draw
/// path alike, since both resolve through the element.
pub(crate) fn placeholder_text_el(
    el: &crate::plot::theme::TextElement,
) -> crate::plot::theme::TextElement {
    let mut el = el.clone();
    el.color = Some(crate::ThemeColor::mix(
        crate::ThemeColor::Paper,
        crate::ThemeColor::Ink,
        0.45,
    ));
    el.underline = Some(true);
    el.font.style = Some(crate::plot::theme::FontStyle::Italic);
    el
}

/// Per-side near-edge margins for an axis title slot, as
/// [`WithMargin`](crate::text::WithMargin) edges `(top, right,
/// bottom, left)`: the title gap goes between the chrome toward the
/// panel and the title's near edge.
fn title_gap_margins(side: AxisSide, gap_px: f64) -> (f64, f64, f64, f64) {
    match side {
        AxisSide::Bottom => (gap_px, 0.0, 0.0, 0.0),
        AxisSide::Top => (0.0, 0.0, gap_px, 0.0),
        AxisSide::Left => (0.0, gap_px, 0.0, 0.0),
        AxisSide::Right => (0.0, 0.0, 0.0, gap_px),
    }
}

/// Inset `rect`'s near edge for `side` by `gap_px`, so the drawn
/// title lands one title gap beyond the slot's panel-side edge —
/// matching the reservation [`title_gap_margins`] adds.
pub(crate) fn inset_title_rect(rect: Rect, side: AxisSide, gap_px: f64) -> Rect {
    match side {
        AxisSide::Bottom => Rect::new(rect.x0, rect.y0 + gap_px, rect.x1, rect.y1),
        AxisSide::Top => Rect::new(rect.x0, rect.y0, rect.x1, rect.y1 - gap_px),
        AxisSide::Left => Rect::new(rect.x0, rect.y0, rect.x1 - gap_px, rect.y1),
        AxisSide::Right => Rect::new(rect.x0 + gap_px, rect.y0, rect.x1, rect.y1),
    }
}

/// Build the `Cell` for a cartesian axis title slot. Vertical sides
/// (Left/Right) wrap the shaped run in a [`RotatedAxisTitleMeasure`]
/// so the slot's column width reflects the rotated text's footprint
/// (one font line height) rather than the natural string width.
/// Either way the slot thickens by the theme's title gap on its near
/// edge, keeping the title clear of the chrome toward the panel.
/// `editable` measures a markdown title as [`label_rich_run`] shapes
/// it for an in-place editor.
pub(crate) fn axis_title_cell(
    title: &str,
    side: AxisSide,
    theme: &crate::plot::theme::Theme,
    dpi: f64,
    images: &std::sync::Arc<crate::image_registry::ImageRegistry>,
    placeholder: bool,
    editable: bool,
) -> Cell {
    let (ch, side_idx) = crate::plot::chrome::axis::axis_side_to_channel_side(side);
    let resolved = theme.resolved_axis(ch, side_idx);
    let root_pt = crate::plot::chrome::root_text_pt(theme);
    let Some(el) = resolved.title else {
        return Cell::empty();
    };
    let el = if placeholder {
        placeholder_text_el(&el)
    } else {
        el
    };
    let style = text_style_from(
        &el,
        root_pt,
        crate::plot::theme::LengthAnchors::from_theme(theme),
    );
    let run = measure_for_element(title, &el, &style, dpi, theme, images, editable);
    let gap_px = crate::plot::chrome::linear_axis::pt_to_px(
        resolved.title_gap.resolve(
            crate::plot::chrome::linear_axis::TITLE_GAP_PT,
            crate::plot::theme::LengthAnchors::from_theme(theme),
        ),
        dpi,
    );
    // The element's own margin reserves alongside the title gap — the
    // draw insets by both.
    let (mt, mr, mb, ml) = el
        .margin
        .or(crate::plot::theme::text_concrete_defaults().margin)
        .expect("text margin default")
        .resolve(
            root_pt,
            crate::plot::theme::LengthAnchors::from_theme(theme),
        );
    let px = dpi / 72.0;
    let (gt, gr, gb, gl) = title_gap_margins(side, gap_px);
    let margins_px = (gt + mt * px, gr + mr * px, gb + mb * px, gl + ml * px);
    // Resolve the draw's rotation: `Along` / `Across` read the side's
    // baseline (0° on Top / Bottom, ±90° on the vertical sides);
    // `Degrees` is absolute. Flat titles measure as themselves;
    // anything rotated draws unconstrained and contributes its
    // rotated bounding box along the slot's primary axis.
    let baseline_deg: f32 = match side {
        AxisSide::Top | AxisSide::Bottom => 0.0,
        AxisSide::Left => -90.0,
        AxisSide::Right => 90.0,
    };
    let angle = el
        .angle
        .or(crate::plot::theme::text_concrete_defaults().angle)
        .expect("text_concrete_defaults sets angle");
    let theta = (angle.resolve(baseline_deg) as f64).to_radians();
    let measured: Box<dyn crate::layout::Measure> = if theta.abs() < 1e-9 {
        run
    } else {
        let (sin, cos) = (theta.sin().abs(), theta.cos().abs());
        let natural_w = run.width_at(f64::INFINITY, dpi);
        let natural_h = run.height_at(f64::INFINITY, dpi);
        Box::new(AngledAxisTitleMeasure {
            rot_w: natural_w * cos + natural_h * sin,
            rot_h: natural_w * sin + natural_h * cos,
            vertical_slot: side.is_vertical(),
        })
    };
    Cell::measured(crate::text::WithMargin::new(measured, margins_px))
}

/// Measure for an axis title drawn rotated into its slot. The draw
/// lays the run out unconstrained and rotates it about the slot
/// centre, so the reservation is the rotated bounding box: its width
/// on a vertical side's column, its height on a horizontal side's
/// row. The cross axis is panel-driven and contributes nothing.
struct AngledAxisTitleMeasure {
    rot_w: f64,
    rot_h: f64,
    vertical_slot: bool,
}

impl crate::layout::Measure for AngledAxisTitleMeasure {
    fn width_hint(&self, _dpi: f64) -> crate::layout::WidthHint {
        if self.vertical_slot {
            crate::layout::WidthHint::Min(self.rot_w)
        } else {
            crate::layout::WidthHint::Min(0.0)
        }
    }

    fn height_at(&self, _width: f64, _dpi: f64) -> f64 {
        if self.vertical_slot {
            0.0
        } else {
            self.rot_h
        }
    }

    fn width_at(&self, _height: f64, _dpi: f64) -> f64 {
        if self.vertical_slot {
            self.rot_w
        } else {
            0.0
        }
    }
}

/// Wrap width for text rotated by `angle_rad` inside a `w` × `h`
/// rect: the rect's extent along the text's own advance direction.
/// Unrotated text wraps at `w` and quarter-turned text at `h`, so a
/// rotated block breaks against the edge it actually runs along
/// rather than the one that happens to be horizontal on screen.
pub(crate) fn rotated_wrap_width(w: f64, h: f64, angle_rad: f64) -> f64 {
    w * angle_rad.cos().abs() + h * angle_rad.sin().abs()
}

/// Translate `transform` so the screen-space bounding box of `local`
/// — a rect in the transform's local frame — lies inside `bounds`,
/// centering it on an axis where the box is larger than the bounds.
/// Rotated text aligns in its own frame, whose axes project wider
/// than the slot on screen; this keeps the drawn block inside the
/// rect the measure reserved without disturbing placements that
/// already fit (a quarter-turned strip label among them).
fn clamp_transform_to_rect(
    transform: crate::geometry::Affine,
    local: Rect,
    bounds: Rect,
) -> crate::geometry::Affine {
    use crate::geometry::Point;
    let corners = [
        Point::new(local.x0, local.y0),
        Point::new(local.x1, local.y0),
        Point::new(local.x0, local.y1),
        Point::new(local.x1, local.y1),
    ];
    let (mut min_x, mut min_y) = (f64::INFINITY, f64::INFINITY);
    let (mut max_x, mut max_y) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
    for c in corners {
        let p = transform * c;
        min_x = min_x.min(p.x);
        min_y = min_y.min(p.y);
        max_x = max_x.max(p.x);
        max_y = max_y.max(p.y);
    }
    let shift = |min: f64, max: f64, lo: f64, hi: f64| {
        if max - min > hi - lo {
            (lo + hi - min - max) * 0.5
        } else if min < lo {
            lo - min
        } else if max > hi {
            hi - max
        } else {
            0.0
        }
    };
    let dx = shift(min_x, max_x, bounds.x0, bounds.x1);
    let dy = shift(min_y, max_y, bounds.y0, bounds.y1);
    crate::geometry::Affine::translate(crate::geometry::Vec2::new(dx, dy)) * transform
}

/// Render `text` styled by `el` inside `rect`, honoring every
/// layout-affecting field on the [`TextElement`]: `margin` insets the
/// rect before wrapping, `align` controls justification along the
/// text's advance direction, `valign` positions
/// the wrapped block across its stacked lines (Top / Middle / Bottom;
/// `Baseline` treated as Top), `angle` rotates the rendered block
/// around the inset's centre (only `Rotation::Degrees(_)` resolves
/// here — `Along` / `Across` need a baseline context and are deferred
/// to per-side helpers like [`draw_axis_title`]). `lineheight` flows
/// through the cached `TextRun` via [`text_style_from`].
///
/// Both alignments live in the **text's own frame**, so a rotated
/// block aligns against the rect's extents projected onto its advance
/// and stacking axes rather than against screen width and height: a
/// quarter-turned label centres along the edge it runs down, and its
/// `valign` moves it across that edge's thickness. Where those
/// projections exceed the rect on screen — any angle that isn't a
/// quarter turn — the drawn block is clamped back inside it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_text_element_in_rect(
    scene: &mut dyn SceneBuilder,
    text: &str,
    el: &crate::plot::theme::TextElement,
    rect: Rect,
    palette: &crate::plot::theme::Palette,
    parent_pt: f64,
    anchors: crate::plot::theme::LengthAnchors,
    dpi: f64,
    pick_id: crate::pick::PickId,
    // `Some` routes through [`crate::text::rich::draw_rich_text`]
    // when `el.markdown == Some(true)` — the sheet drives markdown
    // resolution, and the resolved `TextElement` feeds the base
    // style. `None` disables the rich path unconditionally (used at
    // callsites that don't want markdown, or feature gates that
    // prefer to opt out).
    sheet: Option<&std::sync::Arc<crate::text::rich::RichTextStyleSheet>>,
    // Register the slot's image tags resolve against, ignored when the
    // slot is not markdown.
    images: &std::sync::Arc<crate::image_registry::ImageRegistry>,
) {
    draw_label_element_in_rect(
        scene, text, el, rect, palette, parent_pt, anchors, dpi, pick_id, sheet, images, false,
    );
}

/// [`draw_text_element_in_rect`] for a slot an in-place editor can
/// open: `editable` shapes the markdown path as [`label_rich_run`]
/// does for an editing session, matching what
/// [`text_cell_for_element`] reserved with the same flag.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_label_element_in_rect(
    scene: &mut dyn SceneBuilder,
    text: &str,
    el: &crate::plot::theme::TextElement,
    rect: Rect,
    palette: &crate::plot::theme::Palette,
    parent_pt: f64,
    anchors: crate::plot::theme::LengthAnchors,
    dpi: f64,
    pick_id: crate::pick::PickId,
    sheet: Option<&std::sync::Arc<crate::text::rich::RichTextStyleSheet>>,
    images: &std::sync::Arc<crate::image_registry::ImageRegistry>,
    editable: bool,
) {
    // A filter on the element wraps the whole draw — glyph fill,
    // outline pass, decorations — in one filter layer, clipped to the
    // slot inflated by the effect's reach.
    crate::plot::chrome::with_element_filter(
        scene,
        el.filter.as_ref(),
        rect,
        palette,
        anchors,
        dpi,
        |scene| {
            draw_text_element_unfiltered(
                scene, text, el, rect, palette, parent_pt, anchors, dpi, pick_id, sheet, images,
                editable,
            );
        },
    );
}

/// The text element's draw with no filter handling — the body
/// [`draw_text_element_in_rect`] wraps in a filter layer when the
/// element carries one.
#[allow(clippy::too_many_arguments)]
fn draw_text_element_unfiltered(
    scene: &mut dyn SceneBuilder,
    text: &str,
    el: &crate::plot::theme::TextElement,
    rect: Rect,
    palette: &crate::plot::theme::Palette,
    parent_pt: f64,
    anchors: crate::plot::theme::LengthAnchors,
    dpi: f64,
    pick_id: crate::pick::PickId,
    sheet: Option<&std::sync::Arc<crate::text::rich::RichTextStyleSheet>>,
    images: &std::sync::Arc<crate::image_registry::ImageRegistry>,
    editable: bool,
) {
    use crate::brush::Brush;
    use crate::geometry::{Affine, Vec2};
    use crate::plot::theme::{text_concrete_defaults, HAlign, Rotation, VAlign};
    use crate::text::rich::{draw_rich_text, HAnchor, RichAnchor, VAnchor};
    use crate::text::{draw_text, TextRun};

    let defaults = text_concrete_defaults();
    // Inset by margin (pt → px).
    let margin = el.margin.or(defaults.margin).expect("margin default");
    let (mt, mr, mb, ml) = margin.resolve(parent_pt, anchors);
    let pt_to_px = dpi / 72.0;
    let inset = Rect::new(
        rect.x0 + ml * pt_to_px,
        rect.y0 + mt * pt_to_px,
        (rect.x1 - mr * pt_to_px).max(rect.x0 + ml * pt_to_px),
        (rect.y1 - mb * pt_to_px).max(rect.y0 + mt * pt_to_px),
    );
    let style = text_style_from(el, parent_pt, anchors);
    let color = el
        .color
        .clone()
        .or_else(|| defaults.color.clone())
        .expect("color default");
    let brush = Brush::Solid(color.resolve(palette));
    let outline = text_outline_from(el, palette, dpi, anchors);

    // ── Markdown branch. ──
    //
    // When the slot opts into markdown *and* a style sheet is
    // available, shape the rich pipeline instead of plain text. The
    // resolved `TextElement` feeds `RichTextRun`'s base style so
    // font / size / colour still cascade the same way. Alignment
    // (align / valign / angle) uses the same anchor arithmetic as
    // the plain path — anchor_x/anchor_y derived from HAlign/VAlign,
    // wrap via the same rotated-projection width.
    let use_markdown = matches!(el.markdown, Some(true)) && sheet.is_some();
    if use_markdown {
        let sheet = sheet.expect("sheet checked above");
        let align_h = el.align.or(defaults.align).expect("align default");
        let align_v = el.valign.or(defaults.valign).expect("valign default");
        let angle = el.angle.or(defaults.angle).expect("angle default");
        let angle_rad = match angle {
            Rotation::Degrees(d) => (d as f64).to_radians(),
            Rotation::Along | Rotation::Across => 0.0,
        };
        let inner_w = inset.x1 - inset.x0;
        let inner_h = inset.y1 - inset.y0;
        let along_px = rotated_wrap_width(inner_w, inner_h, angle_rad);
        let cross_px = rotated_wrap_width(inner_h, inner_w, angle_rad);
        let base_brush_col = color.resolve(palette);
        // Fold the element's outline onto the base style so a themed
        // halo survives the markdown path; per-span `text_stroke` in
        // the sheet still overrides it.
        let outlined_sheet: Option<std::sync::Arc<_>> = match (&el.text_stroke, outline.as_ref()) {
            (Some(stroke_color), Some(o)) => {
                let mut s = (**sheet).clone();
                let base = s.get("base").cloned().unwrap_or_default();
                s.set(
                    "base",
                    crate::text::rich::StyleDelta {
                        text_stroke: Some(stroke_color.clone()),
                        text_stroke_width: Some(crate::text::rich::pt(o.stroke.width * 72.0 / dpi)),
                        ..base
                    },
                );
                Some(std::sync::Arc::new(s))
            }
            _ => None,
        };
        let sheet = outlined_sheet.as_ref().unwrap_or(sheet);
        let rich = std::rc::Rc::new(label_rich_run(
            text,
            &style,
            base_brush_col,
            sheet,
            palette,
            dpi,
            images,
            editable,
        ));
        rich.set_max_width(along_px as f32, align_h);
        let block_w = rich.content_width();
        // Inked band, not the stacked box — the same quantity
        // `measure_for_element` reserved. `ink_top` is the empty
        // band the box keeps above the first thing that paints; the
        // origin backs it out so the visible top lands flush with
        // the slot edge, mirroring the plain path's ascender shift.
        let block_h = rich.inked_height();
        let ink_top = rich.ink_top_offset();
        let hf = match align_h {
            HAlign::Start => 0.0,
            HAlign::Center | HAlign::Justify => 0.5,
            HAlign::End => 1.0,
        };
        let vf = match align_v {
            VAlign::Top | VAlign::Baseline => 0.0,
            VAlign::Middle => 0.5,
            VAlign::Bottom => 1.0,
        };
        let anchor = RichAnchor {
            h: HAnchor::Left,
            v: VAnchor::Top,
        };
        let (tx, ty, transform) = if angle_rad.abs() < 1e-9 {
            (
                inset.x0 + (along_px - block_w) * hf,
                inset.y0 + (cross_px - block_h) * vf - ink_top,
                Affine::IDENTITY,
            )
        } else {
            let centre = Vec2::new((inset.x0 + inset.x1) * 0.5, (inset.y0 + inset.y1) * 0.5);
            let transform = Affine::translate(centre)
                * Affine::rotate(angle_rad)
                * Affine::translate(Vec2::new(
                    -along_px * 0.5 + (along_px - block_w) * hf,
                    -cross_px * 0.5 + (cross_px - block_h) * vf - ink_top,
                ));
            // The projected axes are wider than the inset on screen,
            // so a non-quarter-turn block can land outside the slot
            // the measure reserved; clamp the ink's screen bounding
            // box back into it. `content_width` is the wrap box, not
            // the ink: the lines sit inside it at `align_h`'s offset,
            // so bound the ink by the natural width placed the same
            // way — exact for an unwrapped block, the full box for a
            // wrapped one.
            let ink_w = rich.natural_width().min(block_w);
            let ink_x0 = (block_w - ink_w) * hf;
            let ink = Rect::new(ink_x0, ink_top, ink_x0 + ink_w, ink_top + block_h);
            (0.0, 0.0, clamp_transform_to_rect(transform, ink, inset))
        };
        // Retain the placement so an in-place editor can find the very
        // layout on screen.
        scene.record_rich_label(
            &rich,
            crate::text::rich::rich_text_to_device(&rich, tx, ty, anchor, transform),
        );
        draw_rich_text(scene, &rich, tx, ty, anchor, transform, pick_id);
        return;
    }

    let run = TextRun::new(text, &style, dpi);
    let alignment = el.align.or(defaults.align).expect("align default");
    let angle = el.angle.or(defaults.angle).expect("angle default");
    let angle_rad = match angle {
        Rotation::Degrees(d) => (d as f64).to_radians(),
        // Along / Across need a baseline orientation — chrome that
        // knows the baseline (axis titles, polar rails) handles those
        // variants in its own helper. Default to no rotation here.
        Rotation::Along | Rotation::Across => 0.0,
    };
    let inner_w = inset.x1 - inset.x0;
    let inner_h = inset.y1 - inset.y0;
    // Alignment travels with the text, not with the screen box:
    // `align` runs along the advance direction and `valign` across
    // the stacked lines, whatever the rotation. The slot the block
    // gets is therefore the inset projected onto those two rotated
    // axes — `along_px` is the extent the wrap breaks against,
    // `cross_px` its complement.
    let along_px = rotated_wrap_width(inner_w, inner_h, angle_rad);
    let cross_px = rotated_wrap_width(inner_h, inner_w, angle_rad);
    let _ = run.set_max_width(along_px as f32, alignment);
    // Inked height (first-line ascender top → last-line descender
    // bottom) drives layout. `ascender_offset` is the half-leading
    // the parley layout reserves above the first line; the draw
    // helper compensates by shifting the layout up by that much so
    // the visible glyphs land flush with the slot edge.
    let block_w = run.content_width();
    let block_h = run.inked_height();
    let ascender_offset = run.first_line_ascender_offset();
    let valign = el.valign.or(defaults.valign).expect("valign default");
    let cross_offset = match valign {
        VAlign::Top | VAlign::Baseline => 0.0,
        VAlign::Middle => ((cross_px - block_h) * 0.5).max(0.0),
        VAlign::Bottom => (cross_px - block_h).max(0.0),
    };
    if angle_rad.abs() < 1e-9 {
        let (tx, ty) = (inset.x0, inset.y0 + cross_offset - ascender_offset);
        draw_text_outline_pass(scene, outline.as_ref(), &run, tx, ty, Affine::IDENTITY);
        draw_text(scene, &run, tx, ty, &brush, Affine::IDENTITY, pick_id);
    } else {
        // Rotate about the inset's centre and place the layout in the
        // text's own frame. parley has already offset each line inside
        // a box `along_px` wide, so `align` is baked into the glyph
        // positions and the layout origin sits half that box back from
        // the centre. Measuring from the content width instead would
        // apply the alignment a second time and slide the block to one
        // end of the box.
        let centre = Vec2::new((inset.x0 + inset.x1) * 0.5, (inset.y0 + inset.y1) * 0.5);
        let transform = Affine::translate(centre)
            * Affine::rotate(angle_rad)
            * Affine::translate(Vec2::new(
                -along_px * 0.5,
                cross_offset - cross_px * 0.5 - ascender_offset,
            ));
        // The projected axes are wider than the inset on screen, so a
        // non-quarter-turn block can land outside the slot the measure
        // reserved; clamp the ink's screen bounding box back into it.
        let ink_x0 = match alignment {
            HAlign::Start | HAlign::Justify => 0.0,
            HAlign::Center => (along_px - block_w) * 0.5,
            HAlign::End => along_px - block_w,
        };
        let ink = Rect::new(
            ink_x0,
            ascender_offset,
            ink_x0 + block_w,
            ascender_offset + block_h,
        );
        let transform = clamp_transform_to_rect(transform, ink, inset);
        // Both passes take the same transform and origin, so the
        // outline lands exactly under the rotated fill.
        draw_text_outline_pass(scene, outline.as_ref(), &run, 0.0, 0.0, transform);
        draw_text(scene, &run, 0.0, 0.0, &brush, transform, pick_id);
    }
}

/// Draw an axis title into `rect`, honoring `angle` from the theme.
/// `Along` and `Across` resolve against the per-side baseline
/// direction: Top / Bottom baselines run horizontally (0°), Left
/// rotates -90° (text reads bottom-to-top), Right rotates +90°. A
/// concrete `Rotation::Degrees(_)` bypasses that and uses the
/// absolute angle.
///
/// `outline`, when present, is emitted as a stroke-only pass behind
/// the fill.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_axis_title(
    scene: &mut dyn SceneBuilder,
    run: &crate::text::TextRun,
    rect: Rect,
    side: AxisSide,
    brush: &crate::brush::Brush,
    outline: Option<&TextOutline>,
    angle: crate::plot::theme::Rotation,
) {
    use crate::geometry::{Affine, Vec2};
    use crate::plot::theme::HAlign;
    use crate::text::draw_text;
    let cx = (rect.x0 + rect.x1) * 0.5;
    let cy = (rect.y0 + rect.y1) * 0.5;
    let pid = crate::pick::PickId::Skip;
    let baseline_deg: f32 = match side {
        AxisSide::Top | AxisSide::Bottom => 0.0,
        AxisSide::Left => -90.0,
        AxisSide::Right => 90.0,
    };
    let resolved_deg = angle.resolve(baseline_deg);
    let theta = (resolved_deg as f64).to_radians();
    if theta.abs() < 1e-9 {
        let w = (rect.x1 - rect.x0) as f32;
        run.set_max_width(w, HAlign::Center);
        // The reservation holds ink height, so back out the first
        // line's half-leading — the visible top lands flush with the
        // slot edge, the same compensation `draw_text_element_in_rect`
        // applies.
        let y = rect.y0 - run.first_line_ascender_offset();
        draw_text_outline_pass(scene, outline, run, rect.x0, y, Affine::IDENTITY);
        draw_text(scene, run, rect.x0, y, brush, Affine::IDENTITY, pid);
    } else {
        // Lay out unconstrained so the run stays single-line; the
        // surrounding slot drives how much the rotated text can grow.
        let h = run.set_max_width(f32::INFINITY, HAlign::Start) as f64;
        let w = run.content_width();
        let transform = Affine::translate(Vec2::new(cx, cy))
            * Affine::rotate(theta)
            * Affine::translate(Vec2::new(-w * 0.5, -h * 0.5));
        draw_text_outline_pass(scene, outline, run, 0.0, 0.0, transform);
        draw_text(scene, run, 0.0, 0.0, brush, transform, pid);
    }
}

/// Draw an axis title as marquee-flavoured markdown. Mirrors
/// [`draw_axis_title`] but shapes the string via [`RichTextRun`] and
/// draws with [`draw_rich_text`]. `text_stroke` on the axis title's
/// `TextElement` is not applied here — set `text_stroke` on the
/// sheet's `paragraph` class if a haloed markdown axis title is
/// needed. `editable` shapes the run for an in-place editor, as
/// [`label_rich_run`] describes.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_axis_title_markdown(
    scene: &mut dyn SceneBuilder,
    text: &str,
    style: &crate::text::TextStyle,
    fill: crate::color::Color,
    palette: &crate::plot::theme::Palette,
    sheet: &std::sync::Arc<crate::text::rich::RichTextStyleSheet>,
    images: &std::sync::Arc<crate::image_registry::ImageRegistry>,
    dpi: f64,
    rect: Rect,
    side: AxisSide,
    angle: crate::plot::theme::Rotation,
    editable: bool,
) {
    use crate::geometry::{Affine, Vec2};
    use crate::plot::theme::HAlign;
    use crate::text::rich::{draw_rich_text, HAnchor, RichAnchor, VAnchor};
    let cx = (rect.x0 + rect.x1) * 0.5;
    let cy = (rect.y0 + rect.y1) * 0.5;
    let pid = crate::pick::PickId::Skip;
    let baseline_deg: f32 = match side {
        AxisSide::Top | AxisSide::Bottom => 0.0,
        AxisSide::Left => -90.0,
        AxisSide::Right => 90.0,
    };
    let resolved_deg = angle.resolve(baseline_deg);
    let theta = (resolved_deg as f64).to_radians();
    let run = std::rc::Rc::new(label_rich_run(
        text, style, fill, sheet, palette, dpi, images, editable,
    ));
    let anchor = RichAnchor {
        h: HAnchor::Left,
        v: VAnchor::Top,
    };
    let (x, y, transform) = if theta.abs() < 1e-9 {
        let w = (rect.x1 - rect.x0) as f32;
        run.set_max_width(w, HAlign::Center);
        (rect.x0, rect.y0 - run.ink_top_offset(), Affine::IDENTITY)
    } else {
        let w = run.natural_width();
        let h = run.natural_height();
        (
            0.0,
            0.0,
            Affine::translate(Vec2::new(cx, cy))
                * Affine::rotate(theta)
                * Affine::translate(Vec2::new(-w * 0.5, -h * 0.5)),
        )
    };
    // Retain the placement so an in-place editor can find the very
    // layout on screen.
    scene.record_rich_label(
        &run,
        crate::text::rich::rich_text_to_device(&run, x, y, anchor, transform),
    );
    draw_rich_text(scene, &run, x, y, anchor, transform, pid);
}

// ─── BoxMeasure shim ─────────────────────────────────────────────────────────
//
// `Cell::measured` takes `impl Measure + 'static`. The Scale axis path
// returns `Box<dyn Measure>`. Bridge it through a thin wrapper.

pub(crate) struct BoxMeasure(Box<dyn crate::layout::Measure>);

impl BoxMeasure {
    pub(crate) fn new(inner: Box<dyn crate::layout::Measure>) -> Self {
        Self(inner)
    }
}

impl crate::layout::Measure for BoxMeasure {
    fn width_hint(&self, dpi: f64) -> crate::layout::WidthHint {
        self.0.width_hint(dpi)
    }

    fn height_at(&self, width: f64, dpi: f64) -> f64 {
        self.0.height_at(width, dpi)
    }

    fn width_at(&self, height: f64, dpi: f64) -> f64 {
        self.0.width_at(height, dpi)
    }
}

/// Axis-aligned bbox of a single-line run rotated by `angle_deg`.
/// `text_w` / `text_h` are the run's natural (unrotated) pixel size.
pub(crate) fn rotated_bbox(text_w: f64, text_h: f64, angle_deg: f32) -> (f64, f64) {
    let theta = (angle_deg as f64).to_radians();
    let (cos_t, sin_t) = (theta.cos().abs(), theta.sin().abs());
    (
        text_w * cos_t + text_h * sin_t,
        text_w * sin_t + text_h * cos_t,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plot::theme::{TextElement, Theme};
    use crate::text::TextStyle;

    const DPI: f64 = 96.0;

    /// A rotated element's glyphs land inside the rect the slot
    /// reserved, whatever the alignment: alignment in the text's own
    /// frame projects wider than the rect on screen, and the draw
    /// clamps the block back.
    #[test]
    fn rotated_text_stays_inside_its_rect() {
        use crate::plot::theme::{HAlign, Rotation, VAlign};
        use crate::scene::recording::{Op, RecordingScene};

        let rect = Rect::new(20.0, 10.0, 620.0, 310.0);
        for (align, valign) in [
            (HAlign::Start, VAlign::Top),
            (HAlign::Center, VAlign::Middle),
            (HAlign::End, VAlign::Bottom),
        ] {
            for markdown in [false, true] {
                let el = TextElement {
                    angle: Some(Rotation::Degrees(45.0)),
                    align: Some(align),
                    valign: Some(valign),
                    markdown: Some(markdown),
                    ..TextElement::default()
                };
                let theme = Theme::default();
                let sheet = markdown.then(|| markdown_ctx(&theme).sheet);
                let mut scene = RecordingScene::new();
                draw_text_element_in_rect(
                    &mut scene,
                    "A rotated label, long enough to spill",
                    &el,
                    rect,
                    &crate::Palette::default(),
                    11.0,
                    crate::plot::theme::LengthAnchors::DEFAULT,
                    DPI,
                    crate::pick::PickId::Skip,
                    sheet.as_ref(),
                    &crate::image_registry::no_images(),
                );
                // Glyph origins sit on the baseline; the ink the clamp
                // bounds extends roughly an ascent above and a
                // descender below, so allow that slack.
                let slack = 14.0;
                for op in scene.draw_ops() {
                    let Op::DrawGlyphs(run) = op else {
                        continue;
                    };
                    for g in &run.glyphs {
                        let p = run.transform
                            * crate::geometry::Point::new(f64::from(g.x), f64::from(g.y));
                        assert!(
                            p.x >= rect.x0 - slack
                                && p.x <= rect.x1 + slack
                                && p.y >= rect.y0 - slack
                                && p.y <= rect.y1 + slack,
                            "glyph at ({:.1}, {:.1}) escaped {rect:?} ({align:?}/{valign:?}, markdown={markdown})",
                            p.x,
                            p.y,
                        );
                    }
                }
            }
        }
    }

    fn markdown_ctx(theme: &Theme) -> RichChrome {
        let el = TextElement {
            markdown: Some(true),
            ..Default::default()
        };
        rich_chrome_for(&el, theme, DPI, &crate::image_registry::no_images())
            .expect("markdown is on")
    }

    /// An element carrying a filter draws inside a filter layer; one
    /// carrying none draws without.
    #[test]
    fn a_filtered_text_element_draws_inside_a_filter_layer() {
        use crate::scene::recording::{Op, RecordingScene};

        let draw = |filter: Option<agalma::filter::Filter>| {
            let el = TextElement {
                filter,
                ..Default::default()
            };
            let mut scene = RecordingScene::new();
            draw_text_element_in_rect(
                &mut scene,
                "Subtitle",
                &el,
                Rect::new(0.0, 0.0, 200.0, 40.0),
                &crate::Palette::default(),
                11.0,
                crate::plot::theme::LengthAnchors::DEFAULT,
                DPI,
                crate::pick::PickId::Skip,
                None,
                &crate::image_registry::no_images(),
            );
            scene
        };

        let blurred = draw(Some(agalma::filter::Filter::blur(
            agalma::length::Length::Abs(2.0),
        )));
        assert!(
            blurred
                .draw_ops()
                .any(|op| matches!(op, Op::PushFilterLayer { .. })),
            "a blur on the element opens a filter layer"
        );

        let plain = draw(None);
        assert!(
            !plain
                .draw_ops()
                .any(|op| matches!(op, Op::PushFilterLayer { .. })),
            "no filter, no filter layer"
        );
    }

    /// A ChromeRun given a filter context draws inside a filter layer;
    /// given none, it draws bare.
    #[test]
    fn a_chrome_run_with_a_filter_context_draws_inside_a_filter_layer() {
        use crate::scene::recording::{Op, RecordingScene};

        let theme = Theme::default();
        let style = TextStyle::new(11.0);
        let run = ChromeRun::shape("0.5", &style, DPI, None);
        let filter = crate::plot::chrome::ElementFilterCtx::new(
            Some(&agalma::filter::Filter::blur(agalma::length::Length::Abs(
                2.0,
            ))),
            &theme,
            DPI,
        );
        let brush = crate::brush::Brush::Solid(crate::color::Color::BLACK);

        let draw = |filter: Option<&crate::plot::chrome::ElementFilterCtx>| {
            let mut scene = RecordingScene::new();
            run.draw(
                &mut scene,
                0.0,
                0.0,
                &brush,
                None,
                crate::geometry::Affine::IDENTITY,
                crate::pick::PickId::Skip,
                filter,
            );
            scene
        };
        assert!(
            draw(filter.as_ref())
                .draw_ops()
                .any(|op| matches!(op, Op::PushFilterLayer { .. })),
            "a filter context opens a filter layer"
        );
        assert!(
            !draw(None)
                .draw_ops()
                .any(|op| matches!(op, Op::PushFilterLayer { .. })),
            "no filter context, no filter layer"
        );
    }

    /// The placeholder restyle greys, italicizes and underlines — a
    /// stand-in never reads as real ink, on either draw pipeline.
    #[test]
    fn placeholder_styling_greys_italicizes_underlines() {
        let el = TextElement::default();
        let ph = placeholder_text_el(&el);
        assert_eq!(ph.underline, Some(true));
        assert!(matches!(
            ph.font.style,
            Some(crate::plot::theme::FontStyle::Italic)
        ));
        let grey = ph
            .color
            .expect("placeholder sets a color")
            .resolve(&crate::Palette::default());
        for c in &grey.components[0..3] {
            assert!(
                *c > 0.01 && *c < 0.99,
                "placeholder grey sits between paper and ink, got {grey:?}"
            );
        }
    }

    /// The axis-title slot reservation carries the theme's title gap
    /// on its near edge, so an outside title never sits flush against
    /// the axis chrome.
    #[test]
    fn the_axis_title_slot_reserves_the_title_gap() {
        use crate::scales::chrome::AxisSide;

        let gapped = axis_title_cell(
            "Title",
            AxisSide::Bottom,
            &Theme::default(),
            DPI,
            &crate::image_registry::no_images(),
            false,
            false,
        );
        let mut flush_theme = Theme::default();
        flush_theme.plot.axis.all.title_gap = Some(crate::plot::theme::Length::Abs(0.0));
        let flush = axis_title_cell(
            "Title",
            AxisSide::Bottom,
            &flush_theme,
            DPI,
            &crate::image_registry::no_images(),
            false,
            false,
        );

        let gap_px = crate::plot::chrome::linear_axis::TITLE_GAP_PT * DPI / 72.0;
        let with = gapped.into_measure().height_at(200.0, DPI);
        let without = flush.into_measure().height_at(200.0, DPI);
        assert!(
            (with - without - gap_px).abs() < 0.01,
            "the gap adds {gap_px}px to the reservation ({without} → {with})"
        );
    }

    /// A slot that leaves `markdown` unset gets no context, so it
    /// shapes plain text and keeps its separate outline pass.
    #[test]
    fn an_element_without_markdown_gets_no_context() {
        let theme = Theme::default();
        assert!(rich_chrome_for(
            &TextElement::default(),
            &theme,
            DPI,
            &crate::image_registry::no_images()
        )
        .is_none());
    }

    /// Every label a slot shapes has to share the sheet's identity,
    /// or each one misses the cache.
    #[test]
    fn a_slot_reuses_one_shaped_run_across_labels() {
        let theme = Theme::default();
        let ctx = markdown_ctx(&theme);
        let style = TextStyle::new(11.0);
        let a = ChromeRun::shape("42", &style, DPI, Some(&ctx));
        let b = ChromeRun::shape("42", &style, DPI, Some(&ctx));
        let (ChromeRun::Rich(a), ChromeRun::Rich(b)) = (&a, &b) else {
            panic!("markdown context should produce rich runs");
        };
        assert!(
            std::rc::Rc::ptr_eq(a, b),
            "the same label at the same style must hit the cache"
        );
    }

    /// A different label is a different entry — the memo keys on the
    /// source, not just the style.
    #[test]
    fn a_different_label_shapes_its_own_run() {
        let theme = Theme::default();
        let ctx = markdown_ctx(&theme);
        let style = TextStyle::new(11.0);
        let a = ChromeRun::shape("42", &style, DPI, Some(&ctx));
        let b = ChromeRun::shape("43", &style, DPI, Some(&ctx));
        let (ChromeRun::Rich(a), ChromeRun::Rich(b)) = (&a, &b) else {
            panic!("markdown context should produce rich runs");
        };
        assert!(!std::rc::Rc::ptr_eq(a, b));
    }

    /// The metrics a break label anchors on agree between the two
    /// pipelines, which is what keeps a label from moving when a
    /// theme turns markdown on.
    #[test]
    fn both_pipelines_report_the_same_anchoring_metrics() {
        let theme = Theme::default();
        let ctx = markdown_ctx(&theme);
        let style = TextStyle::new(11.0);
        let plain = ChromeRun::shape("Hello", &style, DPI, None);
        let rich = ChromeRun::shape("Hello", &style, DPI, Some(&ctx));
        assert!(
            (plain.width() - rich.width()).abs() < 0.01,
            "widths differ: {} vs {}",
            plain.width(),
            rich.width()
        );
        assert!(
            (plain.cap_height() - rich.cap_height()).abs() < 0.01,
            "cap heights differ: {} vs {}",
            plain.cap_height(),
            rich.cap_height()
        );
        assert!(
            (plain.baseline_offset() - rich.baseline_offset()).abs() < 0.51,
            "baselines differ: {} vs {}",
            plain.baseline_offset(),
            rich.baseline_offset()
        );
    }

    /// `title_gap` reserves room between the rail's labels and the
    /// title: the slot's panel-facing thickness grows by exactly the
    /// gap, whichever the orientation.
    #[test]
    fn the_axis_title_gap_grows_its_slot() {
        use crate::layout::WidthHint;
        use crate::plot::theme::Length;

        let images = crate::image_registry::no_images();
        let base = Theme::default();
        let mut wide = base.clone();
        wide.plot.axis.all.title_gap = Some(Length::Abs(30.0));

        let expect = crate::plot::chrome::linear_axis::pt_to_px(30.0, DPI)
            - crate::plot::chrome::linear_axis::pt_to_px(
                crate::plot::theme::DEFAULT_TITLE_GAP_PT,
                DPI,
            );

        // Horizontal side: the gap adds to the title row's height.
        let height = |theme: &Theme| {
            axis_title_cell(
                "Mileage",
                AxisSide::Bottom,
                theme,
                DPI,
                &images,
                false,
                false,
            )
            .into_measure()
            .height_at(200.0, DPI)
        };
        let gained = height(&wide) - height(&base);
        assert!(
            (gained - expect).abs() < 1e-9,
            "bottom title slot grew by {gained}, expected {expect}"
        );

        // Vertical side: the gap adds to the title column's width.
        let width = |theme: &Theme| match axis_title_cell(
            "Mileage",
            AxisSide::Left,
            theme,
            DPI,
            &images,
            false,
            false,
        )
        .into_measure()
        .width_hint(DPI)
        {
            WidthHint::Min(w) => w,
            other => panic!("axis title columns are height-independent, got {other:?}"),
        };
        let gained = width(&wide) - width(&base);
        assert!(
            (gained - expect).abs() < 1e-9,
            "left title slot grew by {gained}, expected {expect}"
        );
    }
}
