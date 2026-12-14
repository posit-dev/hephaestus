//! Layer filter effects. Restricted to the single-primitive set the
//! sparse-strips rasteriser implements natively and SVG can express with
//! one filter primitive each.
//!
//! A filter applies to the contents of a layer pushed with
//! [`SceneBuilder::push_filter_layer`](crate::SceneBuilder::push_filter_layer):
//! the layer is rasterised on its own, the filter runs over the result, and
//! the filtered image is composited into the parent layer.
//!
//! The architecture — vocabulary, conversion, scene enum — and the
//! per-backend support matrix live in `docs/filters.md`.

use crate::color::Color;
use crate::geometry::Rect;

/// A post-processing effect over a layer's contents.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Filter {
    /// Gaussian blur with the given standard deviation, in pixels. The
    /// visible effect extends roughly 3σ past the layer's contents.
    Blur {
        /// Standard deviation (σ) of the Gaussian kernel. 0 means no blur.
        std_dev: f32,
    },
    /// A blurred, offset copy of the layer's alpha in `color`, composited
    /// beneath the unfiltered layer.
    DropShadow {
        /// Horizontal offset of the shadow, in pixels. Positive shifts right.
        dx: f32,
        /// Vertical offset of the shadow, in pixels. Positive shifts down.
        dy: f32,
        /// Standard deviation (σ) of the shadow's blur kernel.
        std_dev: f32,
        /// Shadow color; its alpha scales the shadow's opacity.
        color: Color,
    },
    /// A drop shadow without its source: the blurred, offset, colored
    /// copy of the layer's alpha alone. A zero offset is a glow — the
    /// emphasis effect.
    DropShadowOnly {
        /// Horizontal offset of the shadow, in pixels. Positive shifts right.
        dx: f32,
        /// Vertical offset of the shadow, in pixels. Positive shifts down.
        dy: f32,
        /// Standard deviation (σ) of the shadow's blur kernel.
        std_dev: f32,
        /// Shadow color; its alpha scales the shadow's opacity.
        color: Color,
    },
    /// Translate the layer's contents.
    Offset {
        /// Horizontal shift, in pixels. Positive moves right.
        dx: f32,
        /// Vertical shift, in pixels. Positive moves down.
        dy: f32,
    },
    /// A solid-color field covering the layer's region, ignoring the
    /// layer's contents. The region is backend-defined: the hybrid
    /// rasterizer computes it from the layer's content bounds, SVG from
    /// the layer clip's. Mostly a building block for composed effects.
    Flood {
        /// The flood color.
        color: Color,
    },
}

impl Filter {
    /// The filter's name, for warnings and diagnostics.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Blur { .. } => "blur",
            Self::DropShadow { .. } => "drop-shadow",
            Self::DropShadowOnly { .. } => "drop-shadow-only",
            Self::Offset { .. } => "offset",
            Self::Flood { .. } => "flood",
        }
    }
}

// ---------- resolving the styling vocabulary ----------

/// A filter the styling vocabulary names but this build cannot render.
///
/// The vocabulary (`agalma::filter`) is deliberately richer than any
/// backend; resolving one against the scene-level set fails for
/// everything outside it. Carries the primitive's name for warnings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnsupportedFilter {
    /// The primitive's spec name, e.g. `"turbulence"`.
    pub kind: &'static str,
}

/// Resolve a styling-vocabulary filter to the scene-level [`Filter`]
/// this build renders: lengths to device pixels (`pt → px` at `dpi`,
/// relative lengths against the line-width anchor), theme colors
/// against `palette`.
///
/// Fails for every primitive outside the scene-level set — including
/// any graph — since a partial execution would produce a picture
/// subtly different from the one asked for.
pub fn resolve_filter(
    filter: &agalma::filter::Filter,
    palette: &crate::plot::theme::Palette,
    anchors: crate::plot::theme::LengthAnchors,
    dpi: f64,
) -> Result<Filter, UnsupportedFilter> {
    use agalma::filter::{Filter as AFilter, FilterPrimitive};

    let px = |len: agalma::Length| -> f32 {
        (len.resolve(anchors.line_width_pt, anchors) * dpi / 72.0) as f32
    };
    let unsupported = |kind: &'static str| UnsupportedFilter { kind };

    match filter {
        AFilter::Single(FilterPrimitive::GaussianBlur { std_dev }) => Ok(Filter::Blur {
            std_dev: px(*std_dev),
        }),
        AFilter::Single(FilterPrimitive::DropShadow {
            dx,
            dy,
            std_dev,
            color,
        }) => Ok(Filter::DropShadow {
            dx: px(*dx),
            dy: px(*dy),
            std_dev: px(*std_dev),
            color: color.resolve(palette),
        }),
        AFilter::Single(FilterPrimitive::DropShadowOnly {
            dx,
            dy,
            std_dev,
            color,
        }) => Ok(Filter::DropShadowOnly {
            dx: px(*dx),
            dy: px(*dy),
            std_dev: px(*std_dev),
            color: color.resolve(palette),
        }),
        AFilter::Single(FilterPrimitive::Offset { dx, dy }) => Ok(Filter::Offset {
            dx: px(*dx),
            dy: px(*dy),
        }),
        AFilter::Single(FilterPrimitive::Flood { color }) => Ok(Filter::Flood {
            color: color.resolve(palette),
        }),
        other => Err(unsupported(other.kind())),
    }
}

/// The clip for a filter layer: the element's bounds inflated by the
/// filter's reach, so the effect lands inside it. A blur reaches 3σ; a
/// drop shadow reaches its offset plus 3σ in the offset direction.
pub fn filter_clip(filter: &Filter, bounds: Rect) -> Rect {
    let (left, top, right, bottom) = match *filter {
        Filter::Blur { std_dev } => {
            let r = 3.0 * std_dev as f64;
            (r, r, r, r)
        }
        Filter::DropShadow {
            dx, dy, std_dev, ..
        }
        | Filter::DropShadowOnly {
            dx, dy, std_dev, ..
        } => {
            let (dx, dy, r) = (dx as f64, dy as f64, 3.0 * std_dev as f64);
            (
                r + (-dx).max(0.0),
                r + (-dy).max(0.0),
                r + dx.max(0.0),
                r + dy.max(0.0),
            )
        }
        Filter::Offset { dx, dy } => {
            let (dx, dy) = (dx as f64, dy as f64);
            ((-dx).max(0.0), (-dy).max(0.0), dx.max(0.0), dy.max(0.0))
        }
        // A flood ignores the layer's contents and fills its clip.
        Filter::Flood { .. } => (0.0, 0.0, 0.0, 0.0),
    };
    Rect::new(
        bounds.x0 - left,
        bounds.y0 - top,
        bounds.x1 + right,
        bounds.y1 + bottom,
    )
}
