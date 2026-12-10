//! [`GeomTheme`] and its per-geom default sub-structs.
//!
//! Every geom's hardcoded `DEFAULT_*` constant has a counterpart
//! here. Geoms read defaults from `ctx.theme.plot.geom.<geom>.<field>` at
//! draw time when no channel binding supplies the value.
//!
//! The defaults are intentionally minimal: only style-related values
//! that a theme might reasonably override. Geometric / semantic
//! defaults (rect band offsets, B-spline degree, partial-wedge
//! sweep) stay as constants in each geom — they describe meaning,
//! not appearance.
//!
//! Colour fields are `Option<ThemeColor>`. `None` gives the
//! "channel-or-nothing" semantic (no channel bound and no theme
//! default = nothing rendered for that aesthetic). `Some(...)` sets
//! a default rendered colour the geom uses when the channel is
//! unbound. Built-in themes populate them with palette-anchored
//! values (ink for fills and strokes), so a geom draws from its
//! positional channels alone; `None` remains available to themes
//! that want an aesthetic to require a channel.
//!
//! Numeric fields are `Option` too: `None` falls back to the
//! documented format constants below (`DEFAULT_POINT_SIZE_PT` and
//! friends) at draw time — the geom counterpart of the element
//! types' `*_concrete_defaults()` safety net. [`GeomTheme::null`]
//! leaves every field unset; the built-in variants' [`Default`]
//! impls populate them.

use std::sync::Arc;

use crate::brush::Sampling;
use crate::plot::geom::ImageFit;
use crate::stroke::{Cap, Join};

use super::element::DEFAULT_LINEWIDTH_PT;
use super::palette::ThemeColor;

/// Draw-time fallback for [`PointDefaults::size_pt`].
pub const DEFAULT_POINT_SIZE_PT: f64 = 5.0;
/// Draw-time fallback for [`PointDefaults::shape`].
pub const DEFAULT_POINT_SHAPE: &str = "circle";
/// Draw-time fallback for [`GeomTheme::marker_outline_pt`].
pub const DEFAULT_MARKER_OUTLINE_PT: f64 = 0.5;
/// Draw-time fallback for [`TextDefaults::size_pt`].
pub const DEFAULT_TEXT_GEOM_SIZE_PT: f64 = 12.0;
/// Draw-time fallback for the `weight` fields.
pub const DEFAULT_GEOM_FONT_WEIGHT: u16 = 400;
/// Draw-time fallback for the `anchor_x` / `anchor_y` fields (0 =
/// left / top, 0.5 = center, 1 = right / bottom).
pub const DEFAULT_GEOM_ANCHOR: f64 = 0.5;
/// Draw-time fallback for [`TextPathDefaults::anchor_x`] — text
/// packs to the start of its path unless themed otherwise (0 =
/// start, 0.5 = centered, 1 = end).
pub const DEFAULT_TEXT_PATH_ANCHOR_X: f64 = 0.0;
/// Draw-time fallback for [`TextFitDefaults::min_font_pt`].
pub const DEFAULT_MIN_FONT_PT: f64 = 6.0;
/// Draw-time fallback for [`TextFitDefaults::max_font_pt`].
pub const DEFAULT_MAX_FONT_PT: f64 = 96.0;
/// Draw-time fallback for [`ImageDefaults::opacity`].
pub const DEFAULT_IMAGE_OPACITY: f64 = 1.0;

/// Per-geom default style values. Read at draw time when a channel
/// binding doesn't supply the value.
#[derive(Debug, Clone, PartialEq)]
pub struct GeomTheme {
    /// Defaults for `PointGeom`.
    pub point: PointDefaults,
    /// Defaults for `LineGeom` (stroke-only).
    pub line: LineDefaults,
    /// Defaults for `SegmentGeom` (stroke-only).
    pub segment: LineDefaults,
    /// Defaults for `PolygonGeom` (fill + stroke).
    pub polygon: ShapeDefaults,
    /// Defaults for `RectGeom` (fill + stroke).
    pub rect: ShapeDefaults,
    /// Defaults for `EllipseGeom` (fill + stroke).
    pub ellipse: ShapeDefaults,
    /// Defaults for `WedgeGeom` (fill + stroke).
    pub wedge: ShapeDefaults,
    /// Defaults for `BSplineGeom` (stroke-only).
    pub bspline: LineDefaults,
    /// Defaults for `RibbonGeom` (fill + stroke).
    pub ribbon: ShapeDefaults,
    /// Defaults for `RibbonBSplineGeom` (fill + stroke). Independent
    /// from `ribbon` so smoothed ribbons can carry their own style.
    pub ribbon_bspline: ShapeDefaults,
    /// Defaults for `TextGeom`.
    pub text: TextDefaults,
    /// Defaults for `TextFitGeom`.
    pub text_fit: TextFitDefaults,
    /// Defaults for `TextPathGeom`.
    pub text_path: TextPathDefaults,
    /// Defaults for `ImageGeom`.
    pub image: ImageDefaults,
    /// Stroke width for shape markers stamped into linetype dash
    /// patterns (used by `LineGeom` and descendants when a
    /// `Marker(...)` step appears in the linetype), pt. `None` reads
    /// [`DEFAULT_MARKER_OUTLINE_PT`].
    pub marker_outline_pt: Option<f64>,
}

impl GeomTheme {
    /// The null geom defaults: no colors (every aesthetic requires a
    /// channel) and every numeric field unset, so draw time falls
    /// back to the format constants. The geom half of the base a
    /// `complete: true` YAML theme merges over.
    pub fn null() -> Self {
        let line = LineDefaults {
            stroke: None,
            linewidth_pt: None,
            cap: Cap::Butt,
            join: Join::Miter,
        };
        let shape = ShapeDefaults {
            fill: None,
            stroke: None,
            linewidth_pt: None,
            cap: Cap::Butt,
            join: Join::Miter,
        };
        Self {
            point: PointDefaults {
                size_pt: None,
                shape: None,
                fill: None,
                stroke: None,
                stroke_width_pt: None,
            },
            line: line.clone(),
            segment: line.clone(),
            polygon: shape.clone(),
            rect: shape.clone(),
            ellipse: shape.clone(),
            wedge: shape.clone(),
            bspline: line.clone(),
            ribbon: shape.clone(),
            ribbon_bspline: shape,
            text: TextDefaults {
                size_pt: None,
                weight: None,
                fill: None,
                anchor_x: None,
                anchor_y: None,
                bg_fill: None,
                bg_stroke: None,
                bg_linewidth_pt: None,
                tracking: 0.0,
                underline: false,
                strikethrough: false,
                text_stroke: None,
                text_linewidth_pt: None,
                markdown: false,
            },
            text_fit: TextFitDefaults {
                min_font_pt: None,
                max_font_pt: None,
                weight: None,
                fill: None,
                bg_fill: None,
                bg_stroke: None,
                bg_linewidth_pt: None,
                tracking: 0.0,
                underline: false,
                strikethrough: false,
                text_stroke: None,
                text_linewidth_pt: None,
                markdown: false,
            },
            text_path: TextPathDefaults {
                size_pt: None,
                weight: None,
                fill: None,
                anchor_x: None,
                anchor_y: None,
                tracking: 0.0,
                underline: false,
                strikethrough: false,
                text_stroke: None,
                text_linewidth_pt: None,
                markdown: false,
            },
            image: ImageDefaults {
                anchor_x: None,
                anchor_y: None,
                fit: ImageFit::Stretch,
                sampling: Sampling::Bilinear,
                opacity: None,
            },
            marker_outline_pt: None,
        }
    }
}

impl Default for GeomTheme {
    fn default() -> Self {
        Self {
            point: PointDefaults::default(),
            line: LineDefaults::default(),
            segment: LineDefaults::default(),
            polygon: ShapeDefaults::default(),
            rect: ShapeDefaults::default(),
            ellipse: ShapeDefaults::default(),
            wedge: ShapeDefaults::default(),
            bspline: LineDefaults::default(),
            ribbon: ShapeDefaults::default(),
            ribbon_bspline: ShapeDefaults::default(),
            text: TextDefaults::default(),
            text_fit: TextFitDefaults::default(),
            text_path: TextPathDefaults::default(),
            image: ImageDefaults::default(),
            marker_outline_pt: Some(DEFAULT_MARKER_OUTLINE_PT),
        }
    }
}

/// Defaults for [`PointGeom`](crate::plot::geom::PointGeom).
#[derive(Debug, Clone, PartialEq)]
pub struct PointDefaults {
    /// Marker diameter in pt when no `"size"` channel is bound.
    /// `None` reads [`DEFAULT_POINT_SIZE_PT`].
    pub size_pt: Option<f64>,
    /// Shape-registry name to use when no `"shape"` channel is
    /// bound. `None` reads [`DEFAULT_POINT_SHAPE`].
    pub shape: Option<Arc<str>>,
    /// Default fill color when no `"fill"` channel is bound.
    /// `None` = no fill rendered.
    pub fill: Option<ThemeColor>,
    /// Default stroke color when no `"stroke"` channel is bound.
    /// `None` = no stroke rendered.
    pub stroke: Option<ThemeColor>,
    /// Stroke width in pt for the marker outline when no
    /// `"linewidth"` channel is bound. `None` reads
    /// [`DEFAULT_LINEWIDTH_PT`].
    pub stroke_width_pt: Option<f64>,
}

impl Default for PointDefaults {
    /// 5pt ink-filled circle marker, no outline. `fill` is populated
    /// so a point layer draws from x / y alone; a theme can still set
    /// it to `None` to require a fill channel.
    fn default() -> Self {
        Self {
            size_pt: Some(DEFAULT_POINT_SIZE_PT),
            shape: Some(Arc::from(DEFAULT_POINT_SHAPE)),
            fill: Some(ThemeColor::Ink),
            stroke: None,
            stroke_width_pt: Some(DEFAULT_LINEWIDTH_PT),
        }
    }
}

/// Defaults for a stroke-only geom — line, segment, B-spline.
#[derive(Debug, Clone, PartialEq)]
pub struct LineDefaults {
    /// Stroke colour when no `"stroke"` channel is bound. Named
    /// `stroke` to match the channel name used throughout the API.
    pub stroke: Option<ThemeColor>,
    /// Stroke width in pt when no `"linewidth"` channel is bound.
    /// `None` reads [`DEFAULT_LINEWIDTH_PT`].
    pub linewidth_pt: Option<f64>,
    /// Stroke endpoint cap style.
    pub cap: Cap,
    /// Stroke segment join style.
    pub join: Join,
}

impl Default for LineDefaults {
    /// 1pt solid ink, butt cap, miter join. `stroke` is populated so
    /// a line layer draws from x / y alone; a theme can set it to
    /// `None` to require a stroke channel.
    fn default() -> Self {
        Self {
            stroke: Some(ThemeColor::Ink),
            linewidth_pt: Some(DEFAULT_LINEWIDTH_PT),
            cap: Cap::Butt,
            join: Join::Miter,
        }
    }
}

/// Defaults for a filled-shape geom — polygon, rect, ellipse, wedge,
/// ribbon. Carries both fill and stroke defaults; either can be
/// `None` to suppress that piece of the rendering.
#[derive(Debug, Clone, PartialEq)]
pub struct ShapeDefaults {
    /// Default fill color when no `"fill"` channel is bound.
    /// `None` = no fill rendered.
    pub fill: Option<ThemeColor>,
    /// Default stroke color when no `"stroke"` channel is bound.
    /// `None` = no stroke rendered.
    pub stroke: Option<ThemeColor>,
    /// Stroke width in pt when no `"linewidth"` channel is bound.
    /// `None` reads [`DEFAULT_LINEWIDTH_PT`].
    pub linewidth_pt: Option<f64>,
    /// Stroke endpoint cap style.
    pub cap: Cap,
    /// Stroke segment join style.
    pub join: Join,
}

impl Default for ShapeDefaults {
    /// Ink fill, no stroke, 1pt butt-cap miter-join. `fill` is
    /// populated so a shape layer draws from its position channels
    /// alone; a theme can set it to `None` to require a fill channel.
    fn default() -> Self {
        Self {
            fill: Some(ThemeColor::Ink),
            stroke: None,
            linewidth_pt: Some(DEFAULT_LINEWIDTH_PT),
            cap: Cap::Butt,
            join: Join::Miter,
        }
    }
}

/// Defaults for [`TextGeom`](crate::plot::geom::TextGeom) and
/// [`TextPathGeom`](crate::plot::geom::TextPathGeom).
#[derive(Debug, Clone, PartialEq)]
pub struct TextDefaults {
    /// Font size in pt when no `"size"` channel is bound. `None`
    /// reads [`DEFAULT_TEXT_GEOM_SIZE_PT`].
    pub size_pt: Option<f64>,
    /// Font weight (CSS 100..=900) when no `"weight"` channel is
    /// bound. `None` reads [`DEFAULT_GEOM_FONT_WEIGHT`].
    pub weight: Option<u16>,
    /// Default text fill colour when no `"fill"` channel is bound.
    /// `None` falls back to the palette's ink at draw time — the
    /// same floor the legend's text key reads.
    pub fill: Option<ThemeColor>,
    /// `"anchor_x"` fallback (0 = left, 0.5 = center, 1 = right).
    /// `None` reads [`DEFAULT_GEOM_ANCHOR`].
    pub anchor_x: Option<f64>,
    /// `"anchor_y"` fallback (0 = top, 0.5 = center, 1 = bottom).
    /// `None` reads [`DEFAULT_GEOM_ANCHOR`].
    pub anchor_y: Option<f64>,
    /// Default background-rect fill colour. `None` = no background
    /// rendered.
    pub bg_fill: Option<ThemeColor>,
    /// Default background-rect stroke colour. `None` = no border
    /// rendered.
    pub bg_stroke: Option<ThemeColor>,
    /// Background outline stroke width in pt when no `"bg_linewidth"`
    /// channel is bound. `None` reads [`DEFAULT_LINEWIDTH_PT`].
    pub bg_linewidth_pt: Option<f64>,
    /// Letter spacing (tracking) in 1/1000 em when no `"tracking"`
    /// channel is bound — `20.0` is `0.02 em`. `0.0` is the natural
    /// font advance.
    pub tracking: f64,
    /// Underline the text when no `"underline"` channel is bound.
    pub underline: bool,
    /// Strike through the text when no `"strikethrough"` channel is
    /// bound.
    pub strikethrough: bool,
    /// Default per-glyph outline colour when no `"text_stroke"`
    /// channel is bound. `None` = no outline. Drawn behind the fill
    /// when both are present.
    pub text_stroke: Option<ThemeColor>,
    /// Default outline thickness in pt when no `"text_linewidth"`
    /// channel is bound. Has no effect unless `text_stroke` resolves
    /// to a colour. `None` reads [`DEFAULT_LINEWIDTH_PT`].
    pub text_linewidth_pt: Option<f64>,
    /// Interpret each row's `"text"` value as marquee-flavoured
    /// markdown (`**bold**`, `{.red x}`, headings, lists, blockquotes,
    /// …) and shape as a [`RichTextRun`](crate::text::rich::RichTextRun)
    /// when no `"markdown"` channel is bound. Off by default so
    /// existing labels render unchanged.
    pub markdown: bool,
}

impl Default for TextDefaults {
    /// 12pt regular black text, centered, 1pt bg outline width. No
    /// background rect by default (caller-bound only). `fill` is
    /// `Some(Ink)` since text without a fill renders nothing; an
    /// unset fill falls back to the palette's ink at draw time.
    fn default() -> Self {
        Self {
            size_pt: Some(DEFAULT_TEXT_GEOM_SIZE_PT),
            weight: Some(DEFAULT_GEOM_FONT_WEIGHT),
            fill: Some(ThemeColor::Ink),
            anchor_x: Some(DEFAULT_GEOM_ANCHOR),
            anchor_y: Some(DEFAULT_GEOM_ANCHOR),
            bg_fill: None,
            bg_stroke: None,
            bg_linewidth_pt: Some(DEFAULT_LINEWIDTH_PT),
            tracking: 0.0,
            underline: false,
            strikethrough: false,
            text_stroke: None,
            text_linewidth_pt: Some(DEFAULT_LINEWIDTH_PT),
            markdown: false,
        }
    }
}

/// Defaults for [`TextPathGeom`](crate::plot::geom::TextPathGeom) —
/// [`TextDefaults`] without the `bg_*` fields, which have no meaning
/// for text laid along a path.
#[derive(Debug, Clone, PartialEq)]
pub struct TextPathDefaults {
    /// Font size in pt when no `"size"` channel is bound. `None`
    /// reads [`DEFAULT_TEXT_GEOM_SIZE_PT`].
    pub size_pt: Option<f64>,
    /// Font weight (CSS 100..=900) when no `"weight"` channel is
    /// bound. `None` reads [`DEFAULT_GEOM_FONT_WEIGHT`].
    pub weight: Option<u16>,
    /// Default text fill colour when no `"fill"` channel is bound.
    /// `None` falls back to the palette's ink at draw time.
    pub fill: Option<ThemeColor>,
    /// Horizontal justification along the path when no `"hjust"`
    /// channel is bound. `None` reads [`DEFAULT_TEXT_PATH_ANCHOR_X`].
    pub anchor_x: Option<f64>,
    /// Perpendicular anchor (0 = top, 0.5 = center, 1 = bottom) when
    /// no `"anchor_y"` channel is bound. `None` reads
    /// [`DEFAULT_GEOM_ANCHOR`].
    pub anchor_y: Option<f64>,
    /// Letter spacing (tracking) in 1/1000 em when no `"tracking"`
    /// channel is bound.
    pub tracking: f64,
    /// Underline the text when no `"underline"` channel is bound.
    pub underline: bool,
    /// Strike through the text when no `"strikethrough"` channel is
    /// bound.
    pub strikethrough: bool,
    /// Default per-glyph outline colour. See
    /// [`TextDefaults::text_stroke`].
    pub text_stroke: Option<ThemeColor>,
    /// Default outline thickness in pt. `None` reads
    /// [`DEFAULT_LINEWIDTH_PT`].
    pub text_linewidth_pt: Option<f64>,
    /// Parse the text as markdown when no `"markdown"` channel is
    /// bound.
    pub markdown: bool,
}

impl Default for TextPathDefaults {
    /// Matches [`TextDefaults::default`] — 12pt regular ink text,
    /// centered on the path.
    fn default() -> Self {
        Self {
            size_pt: Some(DEFAULT_TEXT_GEOM_SIZE_PT),
            weight: Some(DEFAULT_GEOM_FONT_WEIGHT),
            fill: Some(ThemeColor::Ink),
            anchor_x: Some(DEFAULT_TEXT_PATH_ANCHOR_X),
            anchor_y: Some(DEFAULT_GEOM_ANCHOR),
            tracking: 0.0,
            underline: false,
            strikethrough: false,
            text_stroke: None,
            text_linewidth_pt: Some(DEFAULT_LINEWIDTH_PT),
            markdown: false,
        }
    }
}

/// Defaults for [`TextFitGeom`](crate::plot::geom::TextFitGeom).
#[derive(Debug, Clone, PartialEq)]
pub struct TextFitDefaults {
    /// Lower bound on the auto-fit font size in pt. `None` reads
    /// [`DEFAULT_MIN_FONT_PT`].
    pub min_font_pt: Option<f64>,
    /// Upper bound on the auto-fit font size in pt. `None` reads
    /// [`DEFAULT_MAX_FONT_PT`].
    pub max_font_pt: Option<f64>,
    /// Font weight when no `"weight"` channel is bound. `None` reads
    /// [`DEFAULT_GEOM_FONT_WEIGHT`].
    pub weight: Option<u16>,
    /// Default text fill colour.
    pub fill: Option<ThemeColor>,
    /// Default background-rect fill colour.
    pub bg_fill: Option<ThemeColor>,
    /// Default background-rect stroke colour.
    pub bg_stroke: Option<ThemeColor>,
    /// Background outline stroke width in pt. `None` reads
    /// [`DEFAULT_LINEWIDTH_PT`].
    pub bg_linewidth_pt: Option<f64>,
    /// Letter spacing (tracking) in 1/1000 em when no `"tracking"`
    /// channel is bound — `20.0` is `0.02 em`. `0.0` is the natural
    /// font advance.
    pub tracking: f64,
    /// Underline the text when no `"underline"` channel is bound.
    pub underline: bool,
    /// Strike through the text when no `"strikethrough"` channel is
    /// bound.
    pub strikethrough: bool,
    /// Default per-glyph outline colour. See
    /// [`TextDefaults::text_stroke`].
    pub text_stroke: Option<ThemeColor>,
    /// Default per-glyph outline thickness in pt. `None` reads
    /// [`DEFAULT_LINEWIDTH_PT`].
    pub text_linewidth_pt: Option<f64>,
    /// Interpret each row's `"text"` value as marquee-flavoured markdown
    /// and shape it as a
    /// [`RichTextRun`](crate::text::rich::RichTextRun) when no
    /// `"markdown"` channel is bound. See [`TextDefaults::markdown`];
    /// a fitted label is the one text geom where rich text loses
    /// nothing, since a rect is the shape it lays out for.
    pub markdown: bool,
}

impl Default for TextFitDefaults {
    /// 6pt floor, 96pt ceiling, regular weight, ink fill, no bg
    /// fill/border by default.
    fn default() -> Self {
        Self {
            min_font_pt: Some(DEFAULT_MIN_FONT_PT),
            max_font_pt: Some(DEFAULT_MAX_FONT_PT),
            weight: Some(DEFAULT_GEOM_FONT_WEIGHT),
            fill: Some(ThemeColor::Ink),
            bg_fill: None,
            bg_stroke: None,
            bg_linewidth_pt: Some(DEFAULT_LINEWIDTH_PT),
            tracking: 0.0,
            underline: false,
            strikethrough: false,
            text_stroke: None,
            text_linewidth_pt: Some(DEFAULT_LINEWIDTH_PT),
            markdown: false,
        }
    }
}

/// Defaults for [`ImageGeom`](crate::plot::geom::ImageGeom).
///
/// The geometric channels an image shares with `RectGeom` — the band
/// offsets — stay constants in the geom, as `RectGeom`'s do. What is here
/// is the part a theme has an opinion about: where a sized image sits in
/// its box, how an aspect mismatch is resolved, how it is filtered, and
/// how opaque it is.
#[derive(Debug, Clone, PartialEq)]
pub struct ImageDefaults {
    /// `"anchor_x"` fallback (0 = left, 0.5 = center, 1 = right).
    /// `None` reads [`DEFAULT_GEOM_ANCHOR`].
    pub anchor_x: Option<f64>,
    /// `"anchor_y"` fallback (0 = top, 0.5 = center, 1 = bottom).
    /// `None` reads [`DEFAULT_GEOM_ANCHOR`].
    pub anchor_y: Option<f64>,
    /// How an image whose aspect ratio differs from its box is scaled
    /// into it, when no `"fit"` channel is bound.
    pub fit: ImageFit,
    /// Filtering used when the image is drawn at other than its native
    /// size, when no `"sampling"` channel is bound.
    pub sampling: Sampling,
    /// Multiplied with the image's own alpha when no `"opacity"` channel
    /// is bound. `1.0` leaves the image's alpha alone. `None` reads
    /// [`DEFAULT_IMAGE_OPACITY`].
    pub opacity: Option<f64>,
}

impl Default for ImageDefaults {
    /// Centred, stretched to its box, bilinear, fully opaque.
    fn default() -> Self {
        Self {
            anchor_x: Some(DEFAULT_GEOM_ANCHOR),
            anchor_y: Some(DEFAULT_GEOM_ANCHOR),
            fit: ImageFit::Stretch,
            sampling: Sampling::Bilinear,
            opacity: Some(DEFAULT_IMAGE_OPACITY),
        }
    }
}

// ─── Geom parts ─────────────────────────────────────────────────────────────
//
// The sparse mirrors a theme part carries. Every geom field whose
// `None` is itself meaningful (the channel-or-nothing colours, the
// numerics that fall back to the format constants) is tri-state in
// the part: `None` keeps the base, `Some(None)` sets the field's
// `None` (channel-or-nothing, or the constant), `Some(Some(_))`
// sets a value. Fields whose type is concrete (`cap`, `tracking`,
// `markdown`, …) are plain `Option` overrides.

/// Apply a tri-state part field: `None` keeps, `Some(v)` assigns.
macro_rules! apply_tri {
    ($dst:expr, $src:expr) => {
        if let Some(v) = &$src {
            $dst = v.clone();
        }
    };
}

/// Compose a tri-state part field, `own` over `base`.
macro_rules! merge_tri {
    ($own:expr, $base:expr) => {
        $own.clone().or_else(|| $base.clone())
    };
}

/// Compose a plain optional override, `own` over `base`.
macro_rules! merge_opt {
    ($own:expr, $base:expr) => {
        $own.clone().or_else(|| $base.clone())
    };
}

/// Sparse mirror of [`PointDefaults`], carried by theme parts.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PointDefaultsPart {
    /// Point size: `None` keeps the base, `Some(None)` clears to
    /// [`DEFAULT_POINT_SIZE_PT`], `Some(Some(_))` sets.
    pub size_pt: Option<Option<f64>>,
    /// Marker shape name: `None` keeps, `Some(None)` clears to
    /// [`DEFAULT_POINT_SHAPE`], `Some(Some(_))` sets.
    pub shape: Option<Option<Arc<str>>>,
    /// Fill: `None` keeps, `Some(None)` sets channel-or-nothing,
    /// `Some(Some(_))` sets a default color.
    pub fill: Option<Option<ThemeColor>>,
    /// Stroke, same convention as `fill`.
    pub stroke: Option<Option<ThemeColor>>,
    /// Stroke width, same convention as `size_pt`.
    pub stroke_width_pt: Option<Option<f64>>,
}

/// Sparse mirror of [`LineDefaults`], carried by theme parts.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LineDefaultsPart {
    /// Stroke, same convention as [`PointDefaultsPart::fill`].
    pub stroke: Option<Option<ThemeColor>>,
    /// Line width, same convention as [`PointDefaultsPart::size_pt`]
    /// (fallback [`DEFAULT_LINEWIDTH_PT`]).
    pub linewidth_pt: Option<Option<f64>>,
    /// Optional line-cap override.
    pub cap: Option<Cap>,
    /// Optional line-join override.
    pub join: Option<Join>,
}

/// Sparse mirror of [`ShapeDefaults`], carried by theme parts.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ShapeDefaultsPart {
    /// Fill, same convention as [`PointDefaultsPart::fill`].
    pub fill: Option<Option<ThemeColor>>,
    /// Stroke, same convention as [`PointDefaultsPart::fill`].
    pub stroke: Option<Option<ThemeColor>>,
    /// Line width, same convention as [`PointDefaultsPart::size_pt`].
    pub linewidth_pt: Option<Option<f64>>,
    /// Optional line-cap override.
    pub cap: Option<Cap>,
    /// Optional line-join override.
    pub join: Option<Join>,
}

/// Sparse mirror of [`TextDefaults`], carried by theme parts.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TextDefaultsPart {
    /// Text size, same convention as [`PointDefaultsPart::size_pt`]
    /// (fallback [`DEFAULT_TEXT_GEOM_SIZE_PT`]).
    pub size_pt: Option<Option<f64>>,
    /// Font weight, same convention (fallback
    /// [`DEFAULT_GEOM_FONT_WEIGHT`]).
    pub weight: Option<Option<u16>>,
    /// Text color, same convention as [`PointDefaultsPart::fill`].
    pub fill: Option<Option<ThemeColor>>,
    /// Horizontal anchor, same convention as
    /// [`PointDefaultsPart::size_pt`] (fallback [`DEFAULT_GEOM_ANCHOR`]).
    pub anchor_x: Option<Option<f64>>,
    /// Vertical anchor, same convention as `anchor_x`.
    pub anchor_y: Option<Option<f64>>,
    /// Label background fill, same convention as
    /// [`PointDefaultsPart::fill`].
    pub bg_fill: Option<Option<ThemeColor>>,
    /// Label background outline color, same convention as
    /// [`PointDefaultsPart::fill`].
    pub bg_stroke: Option<Option<ThemeColor>>,
    /// Label background outline width, same convention as
    /// [`PointDefaultsPart::size_pt`].
    pub bg_linewidth_pt: Option<Option<f64>>,
    /// Optional tracking override.
    pub tracking: Option<f64>,
    /// Optional underline override.
    pub underline: Option<bool>,
    /// Optional strikethrough override.
    pub strikethrough: Option<bool>,
    /// Text outline color, same convention as
    /// [`PointDefaultsPart::fill`].
    pub text_stroke: Option<Option<ThemeColor>>,
    /// Text outline width, same convention as
    /// [`PointDefaultsPart::size_pt`].
    pub text_linewidth_pt: Option<Option<f64>>,
    /// Optional markdown override.
    pub markdown: Option<bool>,
}

/// Sparse mirror of [`TextPathDefaults`], carried by theme parts —
/// [`TextDefaultsPart`] without the `bg_*` fields.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TextPathDefaultsPart {
    /// Text size, same convention as [`PointDefaultsPart::size_pt`].
    pub size_pt: Option<Option<f64>>,
    /// Font weight, same convention.
    pub weight: Option<Option<u16>>,
    /// Text color, same convention as [`PointDefaultsPart::fill`].
    pub fill: Option<Option<ThemeColor>>,
    /// Horizontal justification along the path, same convention as
    /// [`TextDefaultsPart::anchor_x`].
    pub anchor_x: Option<Option<f64>>,
    /// Vertical anchor, same convention as `anchor_x`.
    pub anchor_y: Option<Option<f64>>,
    /// Optional tracking override.
    pub tracking: Option<f64>,
    /// Optional underline override.
    pub underline: Option<bool>,
    /// Optional strikethrough override.
    pub strikethrough: Option<bool>,
    /// Text outline color, same convention as
    /// [`PointDefaultsPart::fill`].
    pub text_stroke: Option<Option<ThemeColor>>,
    /// Text outline width, same convention as
    /// [`PointDefaultsPart::size_pt`].
    pub text_linewidth_pt: Option<Option<f64>>,
    /// Optional markdown override.
    pub markdown: Option<bool>,
}

/// Sparse mirror of [`TextFitDefaults`], carried by theme parts.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TextFitDefaultsPart {
    /// Minimum font size, same convention as
    /// [`PointDefaultsPart::size_pt`] (fallback [`DEFAULT_MIN_FONT_PT`]).
    pub min_font_pt: Option<Option<f64>>,
    /// Maximum font size, same convention (fallback
    /// [`DEFAULT_MAX_FONT_PT`]).
    pub max_font_pt: Option<Option<f64>>,
    /// Font weight, same convention (fallback
    /// [`DEFAULT_GEOM_FONT_WEIGHT`]).
    pub weight: Option<Option<u16>>,
    /// Text color, same convention as [`PointDefaultsPart::fill`].
    pub fill: Option<Option<ThemeColor>>,
    /// Label background fill, same convention as
    /// [`PointDefaultsPart::fill`].
    pub bg_fill: Option<Option<ThemeColor>>,
    /// Label background outline color, same convention as
    /// [`PointDefaultsPart::fill`].
    pub bg_stroke: Option<Option<ThemeColor>>,
    /// Label background outline width, same convention as
    /// [`PointDefaultsPart::size_pt`].
    pub bg_linewidth_pt: Option<Option<f64>>,
    /// Optional tracking override.
    pub tracking: Option<f64>,
    /// Optional underline override.
    pub underline: Option<bool>,
    /// Optional strikethrough override.
    pub strikethrough: Option<bool>,
    /// Text outline color, same convention as
    /// [`PointDefaultsPart::fill`].
    pub text_stroke: Option<Option<ThemeColor>>,
    /// Text outline width, same convention as
    /// [`PointDefaultsPart::size_pt`].
    pub text_linewidth_pt: Option<Option<f64>>,
    /// Optional markdown override.
    pub markdown: Option<bool>,
}

/// Sparse mirror of [`ImageDefaults`], carried by theme parts.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ImageDefaultsPart {
    /// Horizontal anchor, same convention as
    /// [`PointDefaultsPart::size_pt`] (fallback [`DEFAULT_GEOM_ANCHOR`]).
    pub anchor_x: Option<Option<f64>>,
    /// Vertical anchor, same convention as `anchor_x`.
    pub anchor_y: Option<Option<f64>>,
    /// Optional fit override.
    pub fit: Option<ImageFit>,
    /// Optional sampling override.
    pub sampling: Option<Sampling>,
    /// Opacity, same convention as [`PointDefaultsPart::size_pt`]
    /// (fallback [`DEFAULT_IMAGE_OPACITY`]).
    pub opacity: Option<Option<f64>>,
}

/// Sparse mirror of [`GeomTheme`], carried by theme parts. Each
/// sub-struct applies field-by-field, so a part that tweaks one
/// geom's size leaves every other geom default alone.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GeomThemePart {
    /// Optional point-defaults override.
    pub point: Option<PointDefaultsPart>,
    /// Optional line-defaults override.
    pub line: Option<LineDefaultsPart>,
    /// Optional segment-defaults override.
    pub segment: Option<LineDefaultsPart>,
    /// Optional polygon-defaults override.
    pub polygon: Option<ShapeDefaultsPart>,
    /// Optional rect-defaults override.
    pub rect: Option<ShapeDefaultsPart>,
    /// Optional ellipse-defaults override.
    pub ellipse: Option<ShapeDefaultsPart>,
    /// Optional wedge-defaults override.
    pub wedge: Option<ShapeDefaultsPart>,
    /// Optional bspline-defaults override.
    pub bspline: Option<LineDefaultsPart>,
    /// Optional ribbon-defaults override.
    pub ribbon: Option<ShapeDefaultsPart>,
    /// Optional ribbon-bspline-defaults override.
    pub ribbon_bspline: Option<ShapeDefaultsPart>,
    /// Optional text-defaults override.
    pub text: Option<TextDefaultsPart>,
    /// Optional text-fit-defaults override.
    pub text_fit: Option<TextFitDefaultsPart>,
    /// Optional text-path-defaults override.
    pub text_path: Option<TextPathDefaultsPart>,
    /// Optional image-defaults override.
    pub image: Option<ImageDefaultsPart>,
    /// Marker outline width, same convention as
    /// [`PointDefaultsPart::size_pt`] (fallback
    /// [`DEFAULT_MARKER_OUTLINE_PT`]).
    pub marker_outline_pt: Option<Option<f64>>,
}

macro_rules! geom_part_impl {
    ($part:ident, $full:ident, tri = [$($tri:ident),*], opt = [$($opt:ident),*]) => {
        impl $part {
            /// True when the part states nothing.
            pub fn is_empty(&self) -> bool {
                self == &$part::default()
            }

            /// Apply this override in place onto `defaults`.
            pub fn apply_to(&self, defaults: &mut $full) {
                $(apply_tri!(defaults.$tri, self.$tri);)*
                $(if let Some(v) = self.$opt {
                    defaults.$opt = v;
                })*
            }

            /// The part that means "`self` layered over `base`".
            pub fn merged_over(&self, base: &Self) -> Self {
                Self {
                    $($tri: merge_tri!(self.$tri, base.$tri),)*
                    $($opt: merge_opt!(self.$opt, base.$opt),)*
                }
            }
        }
    };
}

geom_part_impl!(
    PointDefaultsPart,
    PointDefaults,
    tri = [size_pt, shape, fill, stroke, stroke_width_pt],
    opt = []
);
geom_part_impl!(
    LineDefaultsPart,
    LineDefaults,
    tri = [stroke, linewidth_pt],
    opt = [cap, join]
);
geom_part_impl!(
    ShapeDefaultsPart,
    ShapeDefaults,
    tri = [fill, stroke, linewidth_pt],
    opt = [cap, join]
);
geom_part_impl!(
    TextDefaultsPart,
    TextDefaults,
    tri = [
        size_pt,
        weight,
        fill,
        anchor_x,
        anchor_y,
        bg_fill,
        bg_stroke,
        bg_linewidth_pt,
        text_stroke,
        text_linewidth_pt
    ],
    opt = [tracking, underline, strikethrough, markdown]
);
geom_part_impl!(
    TextPathDefaultsPart,
    TextPathDefaults,
    tri = [
        size_pt,
        weight,
        fill,
        anchor_x,
        anchor_y,
        text_stroke,
        text_linewidth_pt
    ],
    opt = [tracking, underline, strikethrough, markdown]
);
geom_part_impl!(
    TextFitDefaultsPart,
    TextFitDefaults,
    tri = [
        min_font_pt,
        max_font_pt,
        weight,
        fill,
        bg_fill,
        bg_stroke,
        bg_linewidth_pt,
        text_stroke,
        text_linewidth_pt
    ],
    opt = [tracking, underline, strikethrough, markdown]
);
geom_part_impl!(
    ImageDefaultsPart,
    ImageDefaults,
    tri = [anchor_x, anchor_y, opacity],
    opt = [fit, sampling]
);

macro_rules! geom_sub_merge {
    ($own:expr, $base:expr) => {
        match (&$own, &$base) {
            (None, b) => b.clone(),
            (Some(o), Some(b)) => Some(o.merged_over(b)),
            (Some(o), None) => Some(o.clone()),
        }
    };
}

impl GeomThemePart {
    /// True when the part states nothing.
    pub fn is_empty(&self) -> bool {
        self == &GeomThemePart::default()
    }

    /// Apply this override in place onto `geom`, sub-struct by
    /// sub-struct.
    pub fn apply_to(&self, geom: &mut GeomTheme) {
        macro_rules! sub {
            ($name:ident) => {
                if let Some(ref part) = self.$name {
                    part.apply_to(&mut geom.$name);
                }
            };
        }
        sub!(point);
        sub!(line);
        sub!(segment);
        sub!(polygon);
        sub!(rect);
        sub!(ellipse);
        sub!(wedge);
        sub!(bspline);
        sub!(ribbon);
        sub!(ribbon_bspline);
        sub!(text);
        sub!(text_fit);
        sub!(text_path);
        sub!(image);
        apply_tri!(geom.marker_outline_pt, self.marker_outline_pt);
    }

    /// The part that means "`self` layered over `base`".
    pub fn merged_over(&self, base: &Self) -> Self {
        Self {
            point: geom_sub_merge!(self.point, base.point),
            line: geom_sub_merge!(self.line, base.line),
            segment: geom_sub_merge!(self.segment, base.segment),
            polygon: geom_sub_merge!(self.polygon, base.polygon),
            rect: geom_sub_merge!(self.rect, base.rect),
            ellipse: geom_sub_merge!(self.ellipse, base.ellipse),
            wedge: geom_sub_merge!(self.wedge, base.wedge),
            bspline: geom_sub_merge!(self.bspline, base.bspline),
            ribbon: geom_sub_merge!(self.ribbon, base.ribbon),
            ribbon_bspline: geom_sub_merge!(self.ribbon_bspline, base.ribbon_bspline),
            text: geom_sub_merge!(self.text, base.text),
            text_fit: geom_sub_merge!(self.text_fit, base.text_fit),
            text_path: geom_sub_merge!(self.text_path, base.text_path),
            image: geom_sub_merge!(self.image, base.image),
            marker_outline_pt: merge_tri!(self.marker_outline_pt, base.marker_outline_pt),
        }
    }
}

impl super::element::SparsePart for GeomThemePart {
    fn merged_over(&self, base: &Self) -> Self {
        GeomThemePart::merged_over(self, base)
    }
}
