//! Per-row resolution helpers shared across geom impls.
//!
//! Every geom maps the same kind of raw `(Channel, Option<&Scale>, row_idx)`
//! triple to a typed visual output (color, pt size, dash pattern, etc.).
//! These helpers centralize that machinery so each geom's draw loop reads
//! as the geom-specific logic only.
//!
//! The helpers all share one principle: scale mapping is applied to the
//! raw `Value` *before* the typed extraction, so a `"size"` column of
//! categorical strings can flow through an ordinal scale to a numeric
//! output, an `"x"` column of dates can flow through a continuous scale
//! to a `[0, 1]` panel fraction, etc.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use crate::brush::Brush;
use crate::color::{Color, ColorSpace};
use crate::geometry::{Affine, Point, Vec2};
use crate::linetype::{draw_linetype_with_markers, emit_marker_shape};
use crate::path::{FillRule, Path};
use crate::pick::PickId;
use crate::plot::scale::{InputRange, Scale, ScaleTypeKind};
use crate::plot::value::{LinetypeStep, Value};
use crate::primitives::PolylineSampler;
use crate::scene::SceneBuilder;
use crate::shape::{ShapeKind, ShapeRegistry, ShapeStyle};
use crate::stroke::{Cap, Join, Stroke};

use super::{Channel, GeomContext};

/// Largest pick id a channel can resolve to.
///
/// The whole `u32` range. Ids used to be packed into a texture's colour
/// channels, which capped them at 24 bits; the index carries them as numbers,
/// so nothing narrows them.
pub(crate) const MAX_PICK_ID: u32 = u32::MAX;

/// A `(channel, scale)` reference pair carried through draw-time
/// channel bundles. Bundling halves the field count of per-geom
/// `*DrawCtx` structs and gives the resolver helpers a natural pair to
/// receive.
#[derive(Clone, Copy, Default)]
pub(crate) struct ChannelBind<'a> {
    pub ch: Option<&'a Channel>,
    pub scale: Option<&'a Scale>,
}

impl<'a> ChannelBind<'a> {
    /// Look up `name` in `channels` for the [`Channel`] handle and in
    /// `ctx` for the matching [`Scale`] handle, bundling them into one
    /// `ChannelBind`. Both lookups are independent — either may return
    /// `None`.
    pub(crate) fn from_ctx(
        channels: &'a HashMap<String, Channel>,
        ctx: &'a GeomContext<'_>,
        name: &str,
    ) -> Self {
        Self {
            ch: channels.get(name),
            scale: ctx.scale_for(name),
        }
    }
}

/// Convert pt to px at the given dpi. The same convention is used for
/// every absolute graphical size (point diameter, stroke linewidth,
/// dash lengths, dash offset).
#[inline]
pub(crate) fn pt_to_px(pt: f64, dpi: f64) -> f64 {
    pt * dpi / 72.0
}

/// A row's absolute pt offset converted to px, or zero when the channel
/// is unbound.
pub(crate) fn offset_px(ch: Option<&Channel>, scale: Option<&Scale>, row: usize, dpi: f64) -> f64 {
    resolve_number_channel(ch, scale, row)
        .map(|pt| pt_to_px(pt, dpi))
        .unwrap_or(0.0)
}

/// Project a row's raw `Value` through an optional position scale to a
/// `[0, 1]` panel fraction, with an optional band-fraction offset folded
/// in. With no scale the input must itself project to a finite f64
/// (numeric or temporal); other variants return `NaN` so the caller
/// skips the row. Without a scale, the band offset is ignored — "band"
/// is a scale-defined concept.
pub(crate) fn resolve_position(raw: &Value, scale: Option<&Scale>, band_offset: f64) -> f64 {
    let mapped = match scale {
        Some(s) => s.map_with_offset(raw, band_offset),
        None => return raw.as_number().unwrap_or(f64::NAN),
    };
    mapped.as_number().unwrap_or(f64::NAN)
}

/// A position scale prepared once per draw, so the per-row map skips
/// work that depends only on the scale. A continuous or temporal
/// scale's map transforms the two fixed domain endpoints on every
/// call; here they are transformed once up front, leaving one forward
/// transform (the row's own value) per row. Every other scale family
/// delegates to [`resolve_position`] unchanged, as does a continuous
/// scale with an output range set (its interpolation is not a plain
/// fraction).
pub(crate) struct PositionMap<'a> {
    scale: Option<&'a Scale>,
    /// Transformed `(domain_min, domain_max)` when the fast path
    /// applies; `None` → delegate.
    endpoints: Option<(f64, f64)>,
}

impl<'a> PositionMap<'a> {
    /// Prepare `scale` for per-row mapping. Costs two transform
    /// evaluations for a continuous scale, nothing otherwise.
    pub(crate) fn new(scale: Option<&'a Scale>) -> Self {
        let endpoints = match scale {
            Some(s)
                if matches!(
                    s.scale_type_kind(),
                    ScaleTypeKind::Continuous | ScaleTypeKind::Temporal(_)
                ) && s.output_range().is_none() =>
            {
                match s.input_range() {
                    Some(InputRange::Continuous { min, max }) => {
                        Some((s.transform().forward(*min), s.transform().forward(*max)))
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        Self { scale, endpoints }
    }

    /// Project a row's raw `Value` to a `[0, 1]` panel fraction — the
    /// same result as [`resolve_position`]. The band offset is a no-op
    /// on the fast path: a continuous scale's band width is 0.
    pub(crate) fn map(&self, raw: &Value, band_offset: f64) -> f64 {
        let Some(s) = self.scale else {
            return raw.as_number().unwrap_or(f64::NAN);
        };
        if let Some((dmin_t, dmax_t)) = self.endpoints {
            let Some(v) = raw.as_number() else {
                return f64::NAN;
            };
            let v_t = s.transform().forward(v);
            let t = if dmax_t == dmin_t {
                0.0
            } else {
                (v_t - dmin_t) / (dmax_t - dmin_t)
            };
            return s.direction().apply_fraction(t);
        }
        s.map_with_offset(raw, band_offset)
            .as_number()
            .unwrap_or(f64::NAN)
    }

    /// Project an already-numeric row value to a `[0, 1]` panel fraction
    /// — the `map` result for a `Value::Number(v)`, without boxing the
    /// number as a `Value` first. For a hot loop over a numeric
    /// `DataColumn` variant, which reads typed slices rather than
    /// materialising one `Value` per row.
    pub(crate) fn map_number(&self, v: f64, band_offset: f64) -> f64 {
        let Some(s) = self.scale else {
            return v;
        };
        if let Some((dmin_t, dmax_t)) = self.endpoints {
            let v_t = s.transform().forward(v);
            let t = if dmax_t == dmin_t {
                0.0
            } else {
                (v_t - dmin_t) / (dmax_t - dmin_t)
            };
            return s.direction().apply_fraction(t);
        }
        s.map_with_offset(&Value::Number(v), band_offset)
            .as_number()
            .unwrap_or(f64::NAN)
    }
}

/// True when the channel can resolve to different values across rows —
/// i.e. it is data-driven. Constant and unset channels are
/// loop-invariant, so a draw loop can resolve them once up front (at
/// row 0) instead of per row.
pub(crate) fn channel_varies_per_row(channel: Option<&Channel>) -> bool {
    matches!(channel, Some(Channel::Data(_) | Channel::RawData(_)))
}

/// Read the raw `Value` at row `i` from a channel and run it through an
/// optional scale. Returns `None` if `channel` itself is `None` (channel
/// unset) — distinct from the scale producing `Value::Null`.
///
/// Constant channels lend their stored value rather than cloning it, so
/// resolving an unscaled constant is allocation-free; data columns and
/// scale-mapped values arrive owned.
///
/// `Channel::Raw*` variants bypass the scale: the wrapped value flows
/// through as-is, regardless of whether a scale is bound to the
/// channel name. This lets callers draw with pre-computed output-unit
/// values (panel fractions, colors, pt sizes) on a plot whose
/// channels otherwise use scales.
fn resolve_value<'a>(
    channel: Option<&'a Channel>,
    scale: Option<&Scale>,
    i: usize,
) -> Option<Cow<'a, Value>> {
    let (raw, bypass_scale) = match channel? {
        Channel::Constant(v) => (Cow::Borrowed(v), false),
        Channel::Data(col) => (Cow::Owned(col.get(i)), false),
        Channel::RawConstant(v) => (Cow::Borrowed(v), true),
        Channel::RawData(col) => (Cow::Owned(col.get(i)), true),
    };
    Some(match (bypass_scale, scale) {
        (true, _) | (false, None) => raw,
        (false, Some(s)) => Cow::Owned(s.map(&raw)),
    })
}

/// Resolve a color channel. Returns `None` when unset or when the
/// resolved value isn't a color — a [`Value::Contrast`] included, so
/// on a geom without a backdrop it drops to the theme fallback. Geoms
/// that know what sits behind their marks use
/// [`resolve_color_choice`] instead. Used for `"fill"` / `"stroke"`.
pub(crate) fn resolve_color_channel(
    channel: Option<&Channel>,
    scale: Option<&Scale>,
    i: usize,
) -> Option<Color> {
    resolve_value(channel, scale, i)?.as_color()
}

/// A resolved color channel's offer: one concrete color, or a choice
/// between two that the backdrop settles. A [`Value::Contrast`] — raw
/// channels only; a scale never outputs one — surfaces as
/// [`Self::Choice`], everything else resolves exactly as
/// [`resolve_color_channel`] reports it.
pub(crate) enum ResolvedColor {
    /// A concrete color, ready to paint.
    Concrete(Color),
    /// Two candidates; [`Self::pick`] chooses the one contrasting more
    /// strongly with the given backdrop.
    Choice(Color, Color),
}

impl ResolvedColor {
    /// The concrete color, picking by backdrop when the channel
    /// offered a choice. `bg = None` takes the first candidate — the
    /// documented fallback for a choice whose consumer has no backdrop
    /// to measure against.
    pub(crate) fn pick(self, bg: Option<Color>) -> Color {
        match self {
            ResolvedColor::Concrete(c) => c,
            ResolvedColor::Choice(a, b) => match bg {
                Some(bg) => crate::color::best_contrast(bg, a, b),
                None => a,
            },
        }
    }
}

/// Resolve a color channel to a [`ResolvedColor`], surfacing a
/// [`Value::Contrast`] as a backdrop-dependent choice. Returns `None`
/// when unset or when the resolved value is neither a color nor a
/// well-formed choice (both candidates colors).
pub(crate) fn resolve_color_choice(
    channel: Option<&Channel>,
    scale: Option<&Scale>,
    i: usize,
) -> Option<ResolvedColor> {
    let value = resolve_value(channel, scale, i)?;
    if let Some(c) = value.as_color() {
        return Some(ResolvedColor::Concrete(c));
    }
    value
        .as_color_choice()
        .map(|(a, b)| ResolvedColor::Choice(a, b))
}

/// The space a color channel's gradient interpolates through: the bound
/// scale's, or the crate default when the channel carries raw colors or
/// no scale is bound. Geoms that blend between two rows' resolved
/// colors — densified vertices under a non-linear projection, spline
/// samples between control points — read it once per mark so the blend
/// follows the same ramp the scale itself walks.
pub(crate) fn channel_color_space(scale: Option<&Scale>) -> ColorSpace {
    scale.map(Scale::color_space).unwrap_or_default()
}

/// Like [`resolve_color_channel`] but falls back to a theme-provided
/// default when the channel resolves to `None`. The fallback arrives
/// pre-resolved — the theme colour is loop-invariant, so callers
/// resolve `ThemeColor` against the palette once before the row loop
/// rather than on every row with an unbound channel.
pub(crate) fn resolve_color_channel_or_theme(
    channel: Option<&Channel>,
    scale: Option<&Scale>,
    i: usize,
    theme_default: Option<Color>,
) -> Option<Color> {
    resolve_color_channel(channel, scale, i).or(theme_default)
}

/// Resolve a fill channel to a brush. A color becomes a solid brush; a
/// [`Value::Brush`] passes through unchanged. Returns `None` when unset
/// or when the resolved value is neither — the same contract as
/// [`resolve_color_channel`], with a wider output type.
pub(crate) fn resolve_brush_channel(
    channel: Option<&Channel>,
    scale: Option<&Scale>,
    i: usize,
) -> Option<Brush> {
    match &*resolve_value(channel, scale, i)? {
        Value::Color(c) => Some(Brush::Solid(*c)),
        Value::Brush(b) => Some((**b).clone()),
        _ => None,
    }
}

/// Like [`resolve_brush_channel`] but falls back to a theme-provided
/// solid when the channel resolves to `None`. See
/// [`resolve_color_channel_or_theme`] for why the theme colour arrives
/// pre-resolved.
pub(crate) fn resolve_brush_channel_or_theme(
    channel: Option<&Channel>,
    scale: Option<&Scale>,
    i: usize,
    theme_default: Option<Color>,
) -> Option<Brush> {
    resolve_brush_channel(channel, scale, i).or_else(|| theme_default.map(Brush::Solid))
}

/// Replace a brush's alpha with `alpha` — the `fill_opacity` companion
/// applied to a brush fill. Solid: the color's alpha; gradient: every
/// stop's alpha; image: the sampler's multiplier; pattern: every
/// element's `Fixed` paint, recursively (roles bind later, to paints
/// that carry their own alpha).
pub(crate) fn brush_override_alpha(brush: Option<Brush>, alpha: Option<f64>) -> Option<Brush> {
    fn override_in(b: &Brush, a: f32) -> Brush {
        use crate::brush::PatternElement as El;
        match b {
            Brush::Solid(c) => {
                let [r, g, blue, _] = c.components;
                Brush::Solid(Color::new([r, g, blue, a]))
            }
            Brush::Gradient(g) => {
                let mut g = g.clone();
                for stop in g.stops.iter_mut() {
                    stop.color.components[3] = a;
                }
                Brush::Gradient(g)
            }
            Brush::Image(i) => {
                let mut i = i.clone();
                i.sampler.alpha = a;
                Brush::Image(i)
            }
            Brush::Pattern(p) => {
                use crate::brush::PatternPaint;
                let mut p = (**p).clone();
                // Roles bind later, to paints that carry their own alpha;
                // the override reaches `Fixed` paints only.
                let override_paint = |paint: &mut PatternPaint| {
                    if let PatternPaint::Fixed(b) = paint {
                        *b = override_in(b, a);
                    }
                };
                for el in &mut p.elements {
                    match el {
                        El::Path { fill, stroke, .. } => {
                            if let Some(f) = fill {
                                override_paint(f);
                            }
                            if let Some(s) = stroke {
                                override_paint(&mut s.1);
                            }
                        }
                        El::Shape { paint, .. } | El::Text { paint, .. } => {
                            override_paint(paint);
                        }
                    }
                }
                Brush::Pattern(std::sync::Arc::new(p))
            }
        }
    }
    let b = brush?;
    let Some(a) = alpha else { return Some(b) };
    Some(override_in(&b, a as f32))
}

/// Resolve an optional numeric channel. Returns `None` when the channel
/// is unset or the resolved value isn't numeric; the caller decides
/// what absence means.
pub(crate) fn resolve_number_channel(
    channel: Option<&Channel>,
    scale: Option<&Scale>,
    i: usize,
) -> Option<f64> {
    resolve_value(channel, scale, i)?.as_number()
}

/// True when the channel resolves to a different value across any pair
/// of rows in `rows`. Used by ribbon-mode dispatch in `LineGeom` /
/// `PolygonGeom` to upgrade from `Op::Stroke` to a per-vertex
/// tessellated mesh only when there is actual within-mark variation.
/// Returns `false` for `Channel::Constant`, unset channels, and data
/// channels whose rows all map to the same value (compared via
/// [`Value::key_eq`] — variant-aware, NaN-canonicalized, same
/// equality the diff machinery uses).
pub(crate) fn channel_varies_across(
    channel: Option<&Channel>,
    scale: Option<&Scale>,
    rows: &[usize],
) -> bool {
    let Some(channel) = channel else { return false };
    if matches!(channel, Channel::Constant(_)) {
        return false;
    }
    let mut first: Option<Value> = None;
    for &i in rows {
        let v = resolve_value(Some(channel), scale, i);
        match (&first, &v) {
            (None, Some(v)) => first = Some(v.clone().into_owned()),
            (Some(a), Some(b)) if !a.key_eq(b) => return true,
            _ => {}
        }
    }
    false
}

/// Resolve a numeric channel with a fallback default. Equivalent to
/// `resolve_number_channel(...).unwrap_or(default)`.
pub(crate) fn resolve_number_channel_or(
    channel: Option<&Channel>,
    scale: Option<&Scale>,
    i: usize,
    default: f64,
) -> f64 {
    resolve_number_channel(channel, scale, i).unwrap_or(default)
}

/// Resolve a length channel that accepts an absolute point size or a
/// factor of `base` (`Value::Relative`, e.g. `.set("bg_padding",
/// rel(0.8))`). What `base` is — a resolved font size, a linewidth —
/// is defined by the consuming channel's docs. Absolute numbers and
/// the fallback are plain pt; a relative value multiplies `base`.
pub(crate) fn resolve_len_channel_or(
    channel: Option<&Channel>,
    scale: Option<&Scale>,
    i: usize,
    base: f64,
    default: f64,
) -> f64 {
    match resolve_value(channel, scale, i).as_deref() {
        Some(Value::Relative(f)) => base * f,
        other => other.and_then(Value::as_number).unwrap_or(default),
    }
}

/// Resolve a boolean channel with a fallback default. Reads
/// `Value::Bool`; any other resolved value (including numeric)
/// falls back to `default` rather than coercing — keeps the channel
/// strictly boolean so a misbound numeric scale doesn't silently
/// flip behavior.
pub(crate) fn resolve_bool_channel_or(
    channel: Option<&Channel>,
    scale: Option<&Scale>,
    i: usize,
    default: bool,
) -> bool {
    match resolve_value(channel, scale, i).as_deref() {
        Some(Value::Bool(b)) => *b,
        _ => default,
    }
}

/// Resolve an `"italic"`-style channel: `Value::Bool`, or the
/// conventional `"italic"` / `"oblique"` / `"normal"` strings. `None`
/// when the channel is unbound or resolves to something else — the
/// caller falls back to the theme's font spec rather than to upright,
/// so an unbound channel inherits a themed slant.
pub(crate) fn resolve_bool_or_italic_string(
    channel: Option<&Channel>,
    scale: Option<&Scale>,
    i: usize,
) -> Option<bool> {
    match resolve_value(channel, scale, i).as_deref() {
        Some(Value::Bool(b)) => Some(*b),
        Some(Value::String(s)) => Some(matches!(&**s, "italic" | "oblique")),
        _ => None,
    }
}

/// Resolve a rotation angle channel. Radians, mathematical CCW (positive
/// rotates +x toward +y in math coords; geoms flip internally when
/// emitting to the y-down render space). Returns `0.0` (no rotation)
/// when the channel is unset or the resolved value isn't numeric.
pub(crate) fn resolve_angle_channel(
    channel: Option<&Channel>,
    scale: Option<&Scale>,
    i: usize,
) -> f64 {
    resolve_number_channel(channel, scale, i).unwrap_or(0.0)
}

/// Resolve a linetype channel to a `LinetypeStep` pattern. Falls back
/// to solid (empty array) when the channel is unset or the resolved
/// value isn't a `Value::Linetype`. The solid fallback is a shared
/// allocation, so an unbound linetype channel costs an `Arc` clone per
/// row rather than a fresh empty array.
pub(crate) fn resolve_linetype_channel(
    channel: Option<&Channel>,
    scale: Option<&Scale>,
    i: usize,
) -> Arc<[LinetypeStep]> {
    /// The shared solid (empty) pattern.
    static SOLID: OnceLock<Arc<[LinetypeStep]>> = OnceLock::new();
    match resolve_value(channel, scale, i).as_deref() {
        Some(Value::Linetype(p)) => p.clone(),
        _ => SOLID
            .get_or_init(|| Arc::from(Vec::<LinetypeStep>::new()))
            .clone(),
    }
}

/// Resolve a string channel with a fallback default. Used by
/// shape-name lookups. Borrows whenever possible — a constant channel
/// or the fallback costs no allocation; only a data-driven string
/// column allocates, since its values arrive owned.
pub(crate) fn resolve_str_channel_or<'a>(
    channel: Option<&'a Channel>,
    scale: Option<&Scale>,
    i: usize,
    default: &'a str,
) -> Cow<'a, str> {
    match resolve_value(channel, scale, i) {
        Some(Cow::Borrowed(v)) => match v.as_str() {
            Some(s) => Cow::Borrowed(s),
            None => Cow::Borrowed(default),
        },
        Some(Cow::Owned(v)) => match v.as_str() {
            Some(s) => Cow::Owned(s.to_owned()),
            None => Cow::Borrowed(default),
        },
        None => Cow::Borrowed(default),
    }
}

/// The `"cap"` channel's string vocabulary: `"butt"` / `"round"` /
/// `"square"`. `None` for anything else.
pub(crate) fn cap_from_str(s: &str) -> Option<Cap> {
    match s {
        "butt" => Some(Cap::Butt),
        "round" => Some(Cap::Round),
        "square" => Some(Cap::Square),
        _ => None,
    }
}

/// The `"join"` channel's string vocabulary: `"miter"` / `"round"` /
/// `"bevel"`. `None` for anything else.
pub(crate) fn join_from_str(s: &str) -> Option<Join> {
    match s {
        "miter" => Some(Join::Miter),
        "round" => Some(Join::Round),
        "bevel" => Some(Join::Bevel),
        _ => None,
    }
}

/// Resolve a cap channel from a string-named value. Recognizes `"butt"`
/// / `"round"` / `"square"`; falls back to `default` otherwise.
pub(crate) fn resolve_cap_channel(
    channel: Option<&Channel>,
    scale: Option<&Scale>,
    i: usize,
    default: Cap,
) -> Cap {
    resolve_value(channel, scale, i)
        .and_then(|v| v.as_str().and_then(cap_from_str))
        .unwrap_or(default)
}

/// Resolve a fit channel from a string-named value. Recognizes
/// `"stretch"` / `"contain"` / `"cover"`; falls back to `default`
/// otherwise.
pub(crate) fn resolve_fit_channel(
    channel: Option<&Channel>,
    scale: Option<&Scale>,
    i: usize,
    default: super::image::ImageFit,
) -> super::image::ImageFit {
    resolve_value(channel, scale, i)
        .and_then(|v| v.as_str().and_then(super::image::fit_from_str))
        .unwrap_or(default)
}

/// Resolve a sampling channel from a string-named value. Recognizes
/// `"nearest"` / `"bilinear"`; falls back to `default` otherwise.
pub(crate) fn resolve_sampling_channel(
    channel: Option<&Channel>,
    scale: Option<&Scale>,
    i: usize,
    default: crate::brush::Sampling,
) -> crate::brush::Sampling {
    resolve_value(channel, scale, i)
        .and_then(|v| v.as_str().and_then(super::image::sampling_from_str))
        .unwrap_or(default)
}

/// Resolve a join channel from a string-named value. Recognizes
/// `"miter"` / `"round"` / `"bevel"`; falls back to `default` otherwise.
pub(crate) fn resolve_join_channel(
    channel: Option<&Channel>,
    scale: Option<&Scale>,
    i: usize,
    default: Join,
) -> Join {
    resolve_value(channel, scale, i)
        .and_then(|v| v.as_str().and_then(join_from_str))
        .unwrap_or(default)
}

/// Build a kurbo [`Stroke`] from the resolved per-mark channels.
///
/// `pattern` is the resolved `LinetypeStep` slice, in line-width
/// units: each `Dash` / `Gap` length multiplies `width_px`. When the
/// pattern contains [`LinetypeStep::Marker`] entries, the markers are
/// silently treated as `Gap(1.0)` here — LineGeom is the only geom
/// that **also** stamps the marker shapes; other stroked geoms use
/// the dashing portion only via this helper. Empty pattern → solid.
pub(crate) fn build_stroke_for_pattern(
    width_px: f64,
    cap: Cap,
    join: Join,
    pattern: &[LinetypeStep],
    offset_pt: f64,
    dpi: f64,
) -> Stroke {
    let mut s = Stroke::new(width_px).with_caps(cap).with_join(join);
    if !pattern.is_empty() {
        let pattern_px: Vec<f64> = pattern
            .iter()
            .map(|step| match step {
                LinetypeStep::Dash(p) | LinetypeStep::Gap(p) => *p * width_px,
                LinetypeStep::Marker(_) => width_px,
            })
            .collect();
        let offset_px = pt_to_px(offset_pt, dpi);
        s = s.with_dashes(offset_px, pattern_px);
    }
    s
}

/// Override the alpha channel of `color` with `alpha` (in `0..=1`).
/// `None` color → `None`; `None` alpha → color unchanged.
pub(crate) fn override_alpha(color: Option<Color>, alpha: Option<f64>) -> Option<Color> {
    let c = color?;
    match alpha {
        None => Some(c),
        Some(a) => {
            let [r, g, b, _] = c.components;
            Some(Color::new([r, g, b, a as f32]))
        }
    }
}

/// Apply per-row pt-space offsets in place to a sequence of projected
/// spline samples. Each sample's spline parameter
/// `u ∈ [0, n_ctrl − 1]` brackets two source rows via
/// `row_for_ctrl`; the lerped pt offset becomes the per-sample shift.
/// Positive `y_offset` follows the project-wide convention "up is
/// positive" — the projected pixel y decrements. No-op when both
/// offset channels are unbound. Shared by spline-based geoms whose
/// draw loop emits projected `(u, point)` samples after spline
/// evaluation.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_per_row_offsets(
    samples: &mut [Point],
    us: &[f64],
    row_for_ctrl: &[usize],
    x_offset_ch: Option<&Channel>,
    x_offset_scale: Option<&Scale>,
    y_offset_ch: Option<&Channel>,
    y_offset_scale: Option<&Scale>,
    dpi: f64,
) {
    if x_offset_ch.is_none() && y_offset_ch.is_none() {
        return;
    }
    let n_rows = row_for_ctrl.len();
    if n_rows == 0 {
        return;
    }
    let row_x = |row: usize| -> f64 {
        resolve_number_channel(x_offset_ch, x_offset_scale, row).unwrap_or(0.0)
    };
    let row_y = |row: usize| -> f64 {
        resolve_number_channel(y_offset_ch, y_offset_scale, row).unwrap_or(0.0)
    };
    let last = n_rows - 1;
    for (idx, &u) in us.iter().enumerate().take(samples.len()) {
        let u_clamped = u.clamp(0.0, last as f64);
        let lo = u_clamped.floor() as usize;
        let hi = (lo + 1).min(last);
        let t = u_clamped - lo as f64;
        let dx_pt = if lo == hi {
            row_x(row_for_ctrl[lo])
        } else {
            let a = row_x(row_for_ctrl[lo]);
            let b = row_x(row_for_ctrl[hi]);
            a + t * (b - a)
        };
        let dy_pt = if lo == hi {
            row_y(row_for_ctrl[lo])
        } else {
            let a = row_y(row_for_ctrl[lo]);
            let b = row_y(row_for_ctrl[hi]);
            a + t * (b - a)
        };
        samples[idx].x += pt_to_px(dx_pt, dpi);
        samples[idx].y -= pt_to_px(dy_pt, dpi);
    }
}

/// Bracket a lap position `u ∈ [0, n]` between control rows,
/// wrapping: the lap-closing sample at exactly `u = n` lands on row
/// 0, and a sample in the final segment brackets the last control
/// row and row 0. Returns `(lo, hi, t)` — indices into the control
/// rows and the lerp fraction between them.
pub(crate) fn bracket_wrapped(u: f64, n_rows: usize) -> (usize, usize, f64) {
    debug_assert!(n_rows > 0);
    let u_wrapped = u.rem_euclid(n_rows as f64);
    let lo = u_wrapped.floor() as usize % n_rows;
    let hi = (lo + 1) % n_rows;
    let t = u_wrapped - u_wrapped.floor();
    (lo, hi, t)
}

/// The closed-ring counterpart of [`apply_per_row_offsets`]: sample
/// parameters run one lap, `u ∈ [0, n]`, and the bracketing rows wrap
/// — a sample in the final segment lerps from the last control row
/// back to row 0.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_per_row_offsets_wrapped(
    samples: &mut [Point],
    us: &[f64],
    row_for_ctrl: &[usize],
    x_offset_ch: Option<&Channel>,
    x_offset_scale: Option<&Scale>,
    y_offset_ch: Option<&Channel>,
    y_offset_scale: Option<&Scale>,
    dpi: f64,
) {
    if x_offset_ch.is_none() && y_offset_ch.is_none() {
        return;
    }
    let n_rows = row_for_ctrl.len();
    if n_rows == 0 {
        return;
    }
    let row_x = |row: usize| -> f64 {
        resolve_number_channel(x_offset_ch, x_offset_scale, row).unwrap_or(0.0)
    };
    let row_y = |row: usize| -> f64 {
        resolve_number_channel(y_offset_ch, y_offset_scale, row).unwrap_or(0.0)
    };
    for (idx, &u) in us.iter().enumerate().take(samples.len()) {
        let (lo, hi, t) = bracket_wrapped(u, n_rows);
        let dx_pt = {
            let a = row_x(row_for_ctrl[lo]);
            let b = row_x(row_for_ctrl[hi]);
            a + t * (b - a)
        };
        let dy_pt = {
            let a = row_y(row_for_ctrl[lo]);
            let b = row_y(row_for_ctrl[hi]);
            a + t * (b - a)
        };
        samples[idx].x += pt_to_px(dx_pt, dpi);
        samples[idx].y -= pt_to_px(dy_pt, dpi);
    }
}

/// Look up the band width (in `[0, 1]` panel fraction) for `raw` on
/// `scale`. Continuous scales return 0 (no bands → no contribution).
/// Discrete / Ordinal / Binned return the band width at the value.
/// Used by geoms that scale a dimension by band fraction (e.g.
/// WedgeGeom's `radius_x_band`).
pub(crate) fn band_width_at(scale: Option<&Scale>, raw: &Value) -> f64 {
    match scale {
        Some(s) => s.band_width_at(raw),
        None => 0.0,
    }
}

/// Resolve a `"pick_id"` channel to a [`PickId`] for row `i`.
///
/// - `channel == None` → `PickId::Skip` (picking opt-out — the channel is
///   unset, so this geom carries no authoring id).
/// - The raw value (Constant or `Data[i]`, run through `scale` if any)
///   must be a finite non-negative integer ≤ `MAX_PICK_ID`. Otherwise
///   the row reports `PickId::Skip` — same convention as `is_finite`
///   skips elsewhere. Non-integer values are also rejected at draw
///   time (an ordinal scale producing a fractional output would be a
///   bug; loudly skipping is more discoverable than silently
///   truncating).
/// - `0` is an ordinary id. It was the no-hit sentinel only while ids were
///   packed into a texture, so a row-index column no longer has to shift.
///
/// Grouped geoms (LineGeom / PolygonGeom) call this with the mark's
/// `first_row` index so each mark gets one pick id from its first
/// row's value — matching the "first-row-of-mark" convention used for
/// every other non-position channel on grouped geoms.
pub(crate) fn resolve_pick_id(
    channel: Option<&Channel>,
    scale: Option<&Scale>,
    i: usize,
) -> PickId {
    let n = match resolve_number_channel(channel, scale, i) {
        Some(n) => n,
        None => return PickId::Skip,
    };
    if !n.is_finite() || n < 0.0 || n > MAX_PICK_ID as f64 || n.trunc() != n {
        return PickId::Skip;
    }
    PickId::Id(n as u32)
}

/// Stroke `path` honouring the full linetype contract — marker-free
/// patterns flow through a plain `Stroke::with_dashes`; patterns
/// containing `Marker(...)` steps route through
/// [`draw_linetype_with_markers`], which walks arc-length and stamps
/// shapes at the right cursor positions.
///
/// `closed` selects the sampler constructor: `true` →
/// [`PolylineSampler::from_closed_path`] (closing edge included), `false`
/// → [`PolylineSampler::from_path`]. `distribute` controls whether the
/// marker walk scales gaps to fit the perimeter exactly — `true` for
/// closed paths (no visible seam at the join), `false` for open lines.
///
/// The geom layer is responsible for resolving the per-row colors,
/// pattern, linewidth, cap, join, and pick id. This helper just plumbs
/// them through the dispatch.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_stroke_with_linetype(
    scene: &mut dyn SceneBuilder,
    path: &Path,
    closed: bool,
    stroke_color: Color,
    marker_fill: Color,
    linewidth_px: f64,
    cap: Cap,
    join: Join,
    dash_pattern: &[LinetypeStep],
    dash_offset_pt: f64,
    xform: Affine,
    pick: PickId,
    shapes: &ShapeRegistry,
    marker_outline_pt: f64,
    dpi: f64,
) {
    if !linewidth_px.is_finite() || linewidth_px <= 0.0 {
        return;
    }
    if super::linetype::is_marker_free(dash_pattern) {
        let stroke_spec =
            build_stroke_for_pattern(linewidth_px, cap, join, dash_pattern, dash_offset_pt, dpi);
        scene.stroke(
            &stroke_spec,
            xform,
            &Brush::Solid(stroke_color),
            None,
            path,
            pick,
        );
        return;
    }
    let samplers = if closed {
        PolylineSampler::from_closed_path(path, 0.5)
    } else {
        PolylineSampler::from_path(path, 0.5)
    };
    let solid_stroke_spec = Stroke::new(linewidth_px).with_caps(cap).with_join(join);
    let dash_offset_px = pt_to_px(dash_offset_pt, dpi);
    draw_linetype_with_markers(
        scene,
        &samplers,
        dash_pattern,
        dash_offset_px,
        linewidth_px,
        marker_fill,
        stroke_color,
        marker_outline_pt,
        &solid_stroke_spec,
        xform,
        shapes,
        dpi,
        pick,
        /* distribute */ closed,
    );
}

// ─── Vertex markers ──────────────────────────────────────────────────────────

/// Channel handles for the per-vertex marker surface (`vertex_marker`
/// and its companions), shared by the multi-vertex geoms.
#[derive(Clone, Copy)]
pub(crate) struct VertexMarkerChannels<'a> {
    /// Shape name stamped at a vertex; empty disables that vertex.
    pub name: Option<&'a Channel>,
    /// Marker size in pt (or `rel(f)` of the vertex's linewidth).
    pub size: Option<&'a Channel>,
    /// Marker interior colour; falls back to the vertex's stroke colour.
    pub fill: Option<&'a Channel>,
    /// Marker outline colour; falls back to the vertex's stroke colour.
    pub stroke: Option<&'a Channel>,
    /// Arc-length trim radius around the vertex in pt.
    pub buffer: Option<&'a Channel>,
}

impl<'a> VertexMarkerChannels<'a> {
    /// Look up the five vertex-marker channels by name.
    pub(crate) fn from_map(channels: &'a std::collections::HashMap<String, Channel>) -> Self {
        VertexMarkerChannels {
            name: channels.get("vertex_marker"),
            size: channels.get("vertex_marker_size"),
            fill: channels.get("vertex_marker_fill"),
            stroke: channels.get("vertex_marker_stroke"),
            buffer: channels.get("vertex_marker_buffer"),
        }
    }

    /// Whether the `vertex_marker` channel is bound at all — the cheap
    /// check geoms use to skip all per-vertex marker work.
    pub(crate) fn is_bound(&self) -> bool {
        self.name.is_some()
    }
}

/// Scale references for the vertex-marker surface, mirroring
/// [`VertexMarkerChannels`].
#[derive(Clone, Copy)]
pub(crate) struct VertexMarkerScales<'a> {
    /// Scale for `vertex_marker`.
    pub name: Option<&'a Scale>,
    /// Scale for `vertex_marker_size`.
    pub size: Option<&'a Scale>,
    /// Scale for `vertex_marker_fill`.
    pub fill: Option<&'a Scale>,
    /// Scale for `vertex_marker_stroke`.
    pub stroke: Option<&'a Scale>,
    /// Scale for `vertex_marker_buffer`.
    pub buffer: Option<&'a Scale>,
}

impl<'a> VertexMarkerScales<'a> {
    /// Look up the five vertex-marker scales by channel name.
    pub(crate) fn from_ctx(ctx: &'a GeomContext<'_>) -> Self {
        VertexMarkerScales {
            name: ctx.scale_for("vertex_marker"),
            size: ctx.scale_for("vertex_marker_size"),
            fill: ctx.scale_for("vertex_marker_fill"),
            stroke: ctx.scale_for("vertex_marker_stroke"),
            buffer: ctx.scale_for("vertex_marker_buffer"),
        }
    }
}

/// A resolved vertex marker for one source row.
#[derive(Clone)]
pub(crate) struct VertexMarkerSpec {
    /// Shape name registered in the [`ShapeRegistry`].
    pub name: String,
    /// Marker size in pt.
    pub size_pt: f64,
    /// Marker interior colour (the vertex's stroke colour when the fill
    /// channel is unset).
    pub fill: Color,
    /// Marker outline colour (the vertex's stroke colour when the
    /// `vertex_marker_stroke` channel is unset).
    pub stroke: Color,
    /// Arc-length trim radius around the vertex in pt. Zero when both
    /// the buffer channel and the marker's own forward extent are zero.
    pub buffer_pt: f64,
    /// Linewidth in pt the marker's outline width follows (the vertex's
    /// own in ribbon mode, the mark's otherwise).
    pub linewidth_pt: f64,
}

/// Resolve one source row's vertex marker. Returns `None` when the
/// `vertex_marker` channel is unset or resolves to an empty name at
/// this row. `linewidth_pt` / `stroke_color` are the vertex's own
/// resolved values (per-row in ribbon mode, per-mark otherwise): the
/// size default and outline width follow the former, the fill and
/// outline colour the latter. A zero / unset `vertex_marker_buffer`
/// is clearance added on top of the marker's own extent, mirroring
/// the endpoint markers' additive auto-clip.
pub(crate) fn resolve_vertex_marker(
    ch: &VertexMarkerChannels<'_>,
    sc: &VertexMarkerScales<'_>,
    row: usize,
    linewidth_pt: f64,
    stroke_color: Color,
    shapes: &ShapeRegistry,
) -> Option<VertexMarkerSpec> {
    let name = resolve_str_channel_or(ch.name, sc.name, row, "").into_owned();
    if name.is_empty() {
        return None;
    }
    let size_pt = resolve_len_channel_or(ch.size, sc.size, row, linewidth_pt, 3.0 * linewidth_pt);
    let buffer_pt = {
        // The user's buffer is clearance *beyond* the marker's own
        // extent — the additive rule `clip_start_radius` follows for
        // endpoint markers. A vertex marker is centred on its vertex,
        // so its extent is the shape's largest half-extent — the
        // centre-based analogue of the endpoint markers' anchor-based
        // auto-clip.
        let auto = shapes
            .get(&name)
            .map(|shape| {
                let bbox = shape.bounding_box();
                let half_w = (bbox.x1 - bbox.x0) * 0.5;
                let half_h = (bbox.y1 - bbox.y0) * 0.5;
                half_w.max(half_h).max(0.0) * size_pt
            })
            .unwrap_or(0.0);
        resolve_number_channel_or(ch.buffer, sc.buffer, row, 0.0) + auto
    };
    Some(VertexMarkerSpec {
        name,
        size_pt,
        fill: resolve_color_channel(ch.fill, sc.fill, row).unwrap_or(stroke_color),
        stroke: resolve_color_channel(ch.stroke, sc.stroke, row).unwrap_or(stroke_color),
        buffer_pt,
        linewidth_pt,
    })
}

/// Stamp a resolved vertex marker upright at `at`, centred on the
/// point: the shape's bounding-box centre lands on the vertex, unlike
/// [`emit_endpoint_marker`], which lands the shape's *anchor* — a
/// tip-oriented reference point — on the curve terminal. The stamp
/// paints over the curve, outlined at the vertex's linewidth floored
/// at [`MIN_MARKER_OUTLINE_PT`], and inherits the mark's pick id.
pub(crate) fn emit_vertex_marker(
    scene: &mut dyn SceneBuilder,
    at: Point,
    spec: &VertexMarkerSpec,
    xform: Affine,
    shapes: &ShapeRegistry,
    dpi: f64,
    pick: PickId,
) {
    let Some(shape) = shapes.get(&spec.name) else {
        return;
    };
    let size_px = pt_to_px(spec.size_pt, dpi);
    if !(size_px.is_finite() && size_px > 0.0) {
        return;
    }
    let bbox = shape.bounding_box();
    let center = Vec2::new((bbox.x0 + bbox.x1) * 0.5, (bbox.y0 + bbox.y1) * 0.5);
    let origin = at.to_vec2() - center * size_px;
    let local = xform * Affine::translate(origin);
    let outline_px = endpoint_marker_outline_px(pt_to_px(spec.linewidth_pt, dpi), dpi);
    match shape.kind() {
        ShapeKind::Paths { paths, style } => {
            // Point-style emission, unlike the endpoint / linetype
            // markers: a fill-style shape gets an outline ring too,
            // and a fully transparent fill or stroke skips its op —
            // transparent fill leaves an open (hollow) marker,
            // transparent stroke a ringless one. The subpaths are
            // stroked under `Affine::scale(size_px)`, so the width is
            // divided by the same factor to land at `outline_px` in
            // output pixels.
            let xform = local * Affine::scale(size_px);
            let outline = Stroke::new(outline_px / size_px);
            for sub in paths {
                match style {
                    ShapeStyle::Fill => {
                        if spec.fill.components[3] > 0.0 {
                            scene.fill(
                                FillRule::NonZero,
                                xform,
                                &Brush::Solid(spec.fill),
                                None,
                                sub,
                                pick,
                            );
                        }
                        if spec.stroke.components[3] > 0.0 {
                            scene.stroke(
                                &outline,
                                xform,
                                &Brush::Solid(spec.stroke),
                                None,
                                sub,
                                pick,
                            );
                        }
                    }
                    ShapeStyle::Stroke => {
                        if spec.stroke.components[3] > 0.0 {
                            scene.stroke(
                                &outline,
                                xform,
                                &Brush::Solid(spec.stroke),
                                None,
                                sub,
                                pick,
                            );
                        }
                    }
                }
            }
        }
        ShapeKind::Glyph { .. } => {
            emit_marker_shape(
                scene,
                shape,
                local,
                size_px,
                spec.fill,
                spec.stroke,
                outline_px,
                pick,
            );
        }
    }
}

/// Minimum outline width for a stamped marker, in pt. A marker's
/// outline follows the curve's linewidth but never thins below this, so
/// hairline curves still get a visible marker edge.
pub(crate) const MIN_MARKER_OUTLINE_PT: f64 = 0.5;

/// Outline width a stamped endpoint marker paints at: the curve's own
/// linewidth, floored at [`MIN_MARKER_OUTLINE_PT`].
pub(crate) fn endpoint_marker_outline_px(linewidth_px: f64, dpi: f64) -> f64 {
    linewidth_px.max(pt_to_px(MIN_MARKER_OUTLINE_PT, dpi))
}

pub(crate) fn auto_endpoint_clip_pt(
    marker_name: &str,
    size_pt: f64,
    invert: bool,
    shapes: &ShapeRegistry,
) -> f64 {
    if marker_name.is_empty() || !size_pt.is_finite() || size_pt <= 0.0 {
        return 0.0;
    }
    let Some(shape) = shapes.get(marker_name) else {
        return 0.0;
    };
    let bbox = shape.bounding_box();
    let anchor = shape.anchor();
    let extent_units = if invert {
        anchor.x - bbox.x0
    } else {
        bbox.x1 - anchor.x
    };
    extent_units.max(0.0) * size_pt
}

/// Compute the outward direction for an endpoint marker.
///
/// The rule: the arrowhead's local +x axis points along
/// the chord from the post-clip endpoint toward the *original* endpoint
/// (i.e. the direction the line "would have continued" if it hadn't
/// been trimmed). When the endpoint wasn't trimmed (`was_clipped =
/// false`), falls back to the terminal polyline edge direction —
/// identical to the chord in that limit.
///
/// Returns a normalized [`Vec2`]; degenerate inputs (single-vertex
/// polyline, coincident neighbor, etc.) return [`Vec2::ZERO`] and the
/// downstream [`emit_endpoint_marker`] no-ops on zero-length vectors.
pub(crate) fn endpoint_outward(
    clipped: &[Point],
    original: &[Point],
    at_start: bool,
    was_clipped: bool,
) -> Vec2 {
    if clipped.len() < 2 {
        return Vec2::ZERO;
    }
    let dir = if was_clipped && !original.is_empty() {
        let (clip_pt, orig_pt) = if at_start {
            (clipped[0], original[0])
        } else {
            (clipped[clipped.len() - 1], original[original.len() - 1])
        };
        orig_pt - clip_pt
    } else if at_start {
        clipped[0] - clipped[1]
    } else {
        let n = clipped.len();
        clipped[n - 1] - clipped[n - 2]
    };
    let len_sq = dir.length_squared();
    if len_sq < 1e-24 {
        Vec2::ZERO
    } else {
        dir / len_sq.sqrt()
    }
}

/// Stamp a registered shape at a polyline endpoint. Mode-B placement:
/// the shape's `anchor()` lands on `placement`; the shape is rotated so
/// its local +x axis aligns with `outward`. `invert` flips the outward
/// direction. No-op if `marker_name` is empty, unknown to the registry,
/// or `outward` is the zero vector.
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_endpoint_marker(
    scene: &mut dyn SceneBuilder,
    placement: Point,
    outward: Vec2,
    invert: bool,
    marker_name: &str,
    size_px: f64,
    marker_fill: Color,
    marker_stroke: Color,
    stroke_width_px: f64,
    xform: Affine,
    shapes: &ShapeRegistry,
    pick: PickId,
) {
    if marker_name.is_empty() {
        return;
    }
    let Some(shape) = shapes.get(marker_name) else {
        return;
    };
    let dir = if invert { -outward } else { outward };
    if dir.length_squared() < 1e-12 {
        return;
    }
    let theta = dir.atan2();
    let rot = Affine::rotate(theta);
    let scaled_anchor = shape.anchor().to_vec2() * size_px;
    let (sn, cs) = theta.sin_cos();
    let anchor_world = Vec2::new(
        cs * scaled_anchor.x - sn * scaled_anchor.y,
        sn * scaled_anchor.x + cs * scaled_anchor.y,
    );
    let origin = placement.to_vec2() - anchor_world;
    let local_unscaled = Affine::translate(origin) * rot;
    emit_marker_shape(
        scene,
        shape,
        xform * local_unscaled,
        size_px,
        marker_fill,
        marker_stroke,
        stroke_width_px,
        pick,
    );
}

/// Return the smallest non-zero value among two non-negative inputs.
/// Treats 0 as "this axis isn't banded" — picks the other axis. If both
/// are 0 (both continuous), returns 0.
///
/// Shared by geoms whose `*_band` channel scales a single dimension
/// against whichever discrete axis offers a band — `WedgeGeom::radius_band`
/// and `PointGeom::size_band`. The semantics match: both-discrete picks
/// the smaller band so the geom fits the cell on both axes;
/// single-discrete uses that axis's band; both-continuous drops the
/// band contribution.
#[inline]
pub(crate) fn smallest_nonzero(a: f64, b: f64) -> f64 {
    match (a > 0.0, b > 0.0) {
        (true, true) => a.min(b),
        (true, false) => a,
        (false, true) => b,
        (false, false) => 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plot::scale::{self, Direction};
    use crate::plot::value::DataColumn;

    fn cat(s: &str) -> Value {
        Value::String(Arc::from(s))
    }

    // ── resolve_position ───────────────────────────────────────────

    #[test]
    fn resolve_position_without_a_scale_passes_the_raw_number_through() {
        assert_eq!(resolve_position(&Value::Number(0.25), None, 0.0), 0.25);
        // Temporal variants project to their canonical f64.
        assert_eq!(resolve_position(&Value::Date(7), None, 0.0), 7.0);
    }

    #[test]
    fn resolve_position_without_a_scale_ignores_the_band_offset() {
        // "Band" is defined by a scale; with none bound there is nothing
        // for the offset to be a fraction of.
        assert_eq!(resolve_position(&Value::Number(0.25), None, 0.5), 0.25);
    }

    #[test]
    fn resolve_position_maps_through_a_bound_scale() {
        let s = scale::continuous(0.0..=10.0);
        assert_eq!(resolve_position(&Value::Number(5.0), Some(&s), 0.0), 0.5);
        assert_eq!(resolve_position(&Value::Number(0.0), Some(&s), 0.0), 0.0);
    }

    #[test]
    fn resolve_position_folds_a_band_offset_into_the_scaled_fraction() {
        let s = scale::discrete([cat("a"), cat("b")]);
        // Band centre of "a" is 0.25 over two bands; a +0.5 band offset
        // walks half a band width (0.5) further along.
        assert_eq!(resolve_position(&cat("a"), Some(&s), 0.0), 0.25);
        assert_eq!(resolve_position(&cat("a"), Some(&s), 0.5), 0.5);
    }

    #[test]
    fn resolve_position_is_nan_for_unmappable_input() {
        // No scale, non-numeric value.
        assert!(resolve_position(&cat("nope"), None, 0.0).is_nan());
        // Scale bound, but the value is outside the domain the scale can
        // map (a category absent from a discrete domain maps to Null).
        let s = scale::discrete([cat("a")]);
        assert!(resolve_position(&cat("zzz"), Some(&s), 0.0).is_nan());
        // Scale bound, value has no numeric projection.
        let c = scale::continuous(0.0..=1.0);
        assert!(resolve_position(&cat("a"), Some(&c), 0.0).is_nan());
    }

    // ── PositionMap ────────────────────────────────────────────────

    /// The prepared map must agree with `resolve_position` across the
    /// scale families: fast-path continuous (identity and transformed,
    /// both directions), delegating discrete, and no scale at all.
    #[test]
    fn position_map_agrees_with_resolve_position() {
        let cases: Vec<Option<Scale>> = vec![
            None,
            Some(scale::continuous(0.0..=10.0)),
            Some(
                scale::continuous(1.0..=1000.0)
                    .with_transform(crate::plot::scale::TransformKind::Log10),
            ),
            Some(scale::continuous(0.0..=10.0).with_direction(Direction::Reversed)),
            Some(scale::discrete([cat("a"), cat("b"), cat("c")])),
        ];
        let inputs = [
            Value::Number(0.0),
            Value::Number(5.0),
            Value::Number(10.0),
            cat("a"),
            cat("zzz"),
            Value::Null,
        ];
        for s in &cases {
            let pm = PositionMap::new(s.as_ref());
            for v in &inputs {
                for band in [0.0, 0.5] {
                    let expected = resolve_position(v, s.as_ref(), band);
                    let got = pm.map(v, band);
                    assert!(
                        got == expected || (got.is_nan() && expected.is_nan()),
                        "{s:?} / {v:?} / band {band}: {got} != {expected}"
                    );
                }
            }
        }
    }

    // ── resolve_color_channel ──────────────────────────────────────

    #[test]
    fn resolve_color_channel_reads_constants_and_columns() {
        let red = crate::color::rgb(1.0, 0.0, 0.0);
        let blue = crate::color::rgb(0.0, 0.0, 1.0);
        let konst = Channel::Constant(Value::Color(red));
        assert_eq!(resolve_color_channel(Some(&konst), None, 3), Some(red));
        let col = Channel::Data(DataColumn::Color(vec![red, blue]));
        assert_eq!(resolve_color_channel(Some(&col), None, 1), Some(blue));
    }

    #[test]
    fn resolve_color_channel_maps_categories_through_a_palette_scale() {
        let red = crate::color::rgb(1.0, 0.0, 0.0);
        let blue = crate::color::rgb(0.0, 0.0, 1.0);
        let s = scale::discrete([cat("a"), cat("b")]).range_colors([red, blue]);
        let col = Channel::Data(DataColumn::String(vec![Arc::from("b"), Arc::from("a")]));
        assert_eq!(resolve_color_channel(Some(&col), Some(&s), 0), Some(blue));
        assert_eq!(resolve_color_channel(Some(&col), Some(&s), 1), Some(red));
    }

    #[test]
    fn resolve_color_channel_is_none_when_unset_or_not_a_color() {
        assert_eq!(resolve_color_channel(None, None, 0), None);
        let numeric = Channel::Constant(Value::Number(1.0));
        assert_eq!(resolve_color_channel(Some(&numeric), None, 0), None);
    }

    // ── resolve_number_channel_or ──────────────────────────────────

    #[test]
    fn resolve_number_channel_or_falls_back_when_unset_or_non_numeric() {
        assert_eq!(resolve_number_channel_or(None, None, 0, 4.5), 4.5);
        let text = Channel::Constant(cat("big"));
        assert_eq!(resolve_number_channel_or(Some(&text), None, 0, 4.5), 4.5);
        let ok = Channel::Data(DataColumn::F64(vec![1.0, 2.0]));
        assert_eq!(resolve_number_channel_or(Some(&ok), None, 1, 4.5), 2.0);
    }

    #[test]
    fn resolve_len_channel_or_multiplies_relative_by_base() {
        // A relative constant multiplies the caller-supplied base.
        let rel_ch = Channel::Constant(Value::Relative(0.5));
        assert_eq!(
            resolve_len_channel_or(Some(&rel_ch), None, 0, 12.0, 3.0),
            6.0
        );
        // Absolute numbers stay absolute — the base is ignored.
        let abs_ch = Channel::Constant(Value::Number(4.0));
        assert_eq!(
            resolve_len_channel_or(Some(&abs_ch), None, 0, 12.0, 3.0),
            4.0
        );
        // Unset channel falls back to the default.
        assert_eq!(resolve_len_channel_or(None, None, 0, 12.0, 3.0), 3.0);
        // A per-row relative column resolves per row.
        let col = Channel::RawData(DataColumn::Relative(vec![1.0, 2.0]));
        assert_eq!(resolve_len_channel_or(Some(&col), None, 1, 12.0, 3.0), 24.0);
    }

    #[test]
    fn resolve_number_channel_or_takes_the_scaled_output_not_the_raw_value() {
        // A categorical column driving a size channel through an ordinal
        // scale: the default must not win over the mapped value.
        let s = scale::ordinal([cat("small"), cat("large")]).range_numbers([2.0, 20.0]);
        let col = Channel::Data(DataColumn::String(vec![Arc::from("large")]));
        assert_eq!(
            resolve_number_channel_or(Some(&col), Some(&s), 0, 4.5),
            20.0
        );
    }

    // ── channel_varies_across ──────────────────────────────────────

    #[test]
    fn channel_varies_across_is_false_for_unset_and_constant_channels() {
        assert!(!channel_varies_across(None, None, &[0, 1, 2]));
        let konst = Channel::Constant(Value::Number(1.0));
        assert!(!channel_varies_across(Some(&konst), None, &[0, 1, 2]));
    }

    #[test]
    fn channel_varies_across_detects_differing_rows() {
        let col = Channel::Data(DataColumn::F64(vec![1.0, 1.0, 2.0]));
        assert!(channel_varies_across(Some(&col), None, &[0, 1, 2]));
        // Only the rows asked about count.
        assert!(!channel_varies_across(Some(&col), None, &[0, 1]));
        assert!(!channel_varies_across(Some(&col), None, &[2]));
        assert!(!channel_varies_across(Some(&col), None, &[]));
    }

    #[test]
    fn channel_varies_across_is_false_when_the_scale_flattens_the_rows() {
        // Distinct inputs collapsing onto one output is not variation —
        // the ribbon-mode upgrade must stay off.
        let flat = scale::continuous(0.0..=10.0).range_numbers([7.0]);
        let col = Channel::Data(DataColumn::F64(vec![1.0, 5.0, 9.0]));
        assert!(channel_varies_across(Some(&col), None, &[0, 1, 2]));
        assert!(!channel_varies_across(Some(&col), Some(&flat), &[0, 1, 2]));
    }

    #[test]
    fn channel_varies_across_compares_variants_not_numeric_projections() {
        // `Date(1)` and `Number(1.0)` both project to 1.0 but are
        // distinct keys, matching the diff machinery's equality.
        let dates = Channel::Data(DataColumn::Date(vec![1, 1]));
        assert!(!channel_varies_across(Some(&dates), None, &[0, 1]));
        let mixed = Channel::Data(DataColumn::F64(vec![1.0, 1.0]));
        assert!(!channel_varies_across(Some(&mixed), None, &[0, 1]));
    }

    // ── pt_to_px ───────────────────────────────────────────────────

    #[test]
    fn pt_to_px_scales_by_dpi_over_seventy_two() {
        assert_eq!(pt_to_px(72.0, 96.0), 96.0);
        assert_eq!(pt_to_px(12.0, 72.0), 12.0);
        assert_eq!(pt_to_px(10.0, 144.0), 20.0);
        assert_eq!(pt_to_px(0.0, 96.0), 0.0);
    }

    // ── Raw* channels ──────────────────────────────────────────────

    #[test]
    fn raw_constant_bypasses_a_bound_scale() {
        let s = scale::continuous(0.0..=10.0);
        let scaled = Channel::Constant(Value::Number(5.0));
        let raw = Channel::RawConstant(Value::Number(5.0));
        assert_eq!(
            resolve_number_channel(Some(&scaled), Some(&s), 0),
            Some(0.5)
        );
        assert_eq!(resolve_number_channel(Some(&raw), Some(&s), 0), Some(5.0));
    }

    #[test]
    fn raw_data_bypasses_a_bound_scale() {
        let red = crate::color::rgb(1.0, 0.0, 0.0);
        let blue = crate::color::rgb(0.0, 0.0, 1.0);
        let palette = scale::discrete([cat("a"), cat("b")]).range_colors([red, blue]);
        // A raw column of colors ignores the palette bound to the name.
        let raw = Channel::RawData(DataColumn::Color(vec![blue, red]));
        assert_eq!(
            resolve_color_channel(Some(&raw), Some(&palette), 0),
            Some(blue)
        );
        let raw_positions = Channel::RawData(DataColumn::F64(vec![0.9]));
        let s = scale::continuous(0.0..=10.0);
        assert_eq!(
            resolve_number_channel(Some(&raw_positions), Some(&s), 0),
            Some(0.9)
        );
    }

    #[test]
    fn raw_channels_do_not_vary_when_their_rows_agree() {
        // Variance detection runs on the post-bypass values, so a scale
        // that would have spread the rows apart has no say.
        let s = scale::continuous(0.0..=10.0).with_direction(Direction::Reversed);
        let raw = Channel::RawData(DataColumn::F64(vec![0.3, 0.3]));
        assert!(!channel_varies_across(Some(&raw), Some(&s), &[0, 1]));
        let raw_varying = Channel::RawData(DataColumn::F64(vec![0.3, 0.7]));
        assert!(channel_varies_across(Some(&raw_varying), Some(&s), &[0, 1]));
    }
}
