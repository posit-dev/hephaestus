//! `DensityGeom` — a 2D histogram of the data, drawn as one raster image.
//!
//! Where [`PointGeom`](crate::plot::PointGeom) draws one marker per row,
//! this geom aggregates: every row is projected to its panel pixel, binned
//! into a grid at the panel's own resolution, and the per-bin totals are
//! painted as a single image through
//! [`SceneBuilder::draw_image`](crate::scene::SceneBuilder::draw_image).
//! Past the point where markers overplot into a solid mass, the binned
//! image is both the faster and the more honest representation — one
//! marker per row makes the picture independent of the data beyond the
//! pixel grid, so nothing is lost by aggregating there first.
//!
//! Because binning happens at draw time against the panel rect the
//! composition solver produced, the aggregation always matches the output
//! resolution: a plot document re-solved at a different size re-bins, and
//! a zoom that narrows the position scales re-bins at the new mapping.
//!
//! Channels consumed:
//!
//! - `"x"`, `"y"` — position (required; data; numeric).
//! - `"z"` — third spatial position (optional; numeric data). Read only
//!   by projections that consume a third spatial channel (Ternary, as
//!   its third barycentric weight); ignored elsewhere.
//! - `"weight"` — per-row contribution to its bin (optional; numeric;
//!   defaults to `1.0`, i.e. a count). A sum over a measure column turns
//!   the image into a binned aggregate rather than a density.
//! - `"fill"` — the colour ramp (optional). A continuous colour scale
//!   bound to this channel maps the bin value to a colour, which is how
//!   a density colourbar is wired up; the `"value"` channel chooses
//!   whether the scale sees a normalised density or a raw count.
//!   Without a bound scale, a constant colour (or the theme's point
//!   fill) becomes the hue of an alpha ramp whose opacity tracks the
//!   normalised density — the binned equivalent of translucent
//!   overplotting.
//! - `"value"` — `"density"` (default) or `"count"`: what a bound
//!   `"fill"` scale is fed per bin. `"density"` normalises by the
//!   densest bin (after `"transform"`), so the scale's domain is
//!   `t ∈ [0, 1]` and the mapping is right whatever the totals are.
//!   `"count"` hands the scale the raw bin total, so a consumer who
//!   roughly knows the range can set the domain in counts — and a
//!   colourbar reads in counts. `"transform"` is ignored in `"count"`
//!   mode. Without a bound `"fill"` scale the two are equivalent: the
//!   alpha-ramp fallback always normalises by the densest bin.
//! - `"transform"` — `"linear"` (default), `"sqrt"` or `"log"`: the
//!   compression applied to bin totals before normalising, so a sparse
//!   tail stays visible next to a dense core.
//! - `"bin_width"`, `"bin_height"` — bin size in device pixels
//!   (optional; default `1.0`, one bin per output pixel). Larger values
//!   coarsen the grid, which reads as a heatmap.
//! - `"sampling"` — `"nearest"` (default) or `"bilinear"` resampling of
//!   the bin grid.
//! - `"opacity"` — multiplier over the whole image (optional; default
//!   `1.0`).
//! - `"pick_id"` — the id the whole image reports when picked.
//!
//! The draw is a single image, so `"value"`, `"transform"`, `"sampling"`,
//! `"opacity"` and `"pick_id"` resolve once per draw (at row 0): a
//! per-row data column on any of them is accepted but only its first
//! row is read.
//!
//! The observed range is itself available: [`DensityGeom::last_aggregation`]
//! reports the densest bin's total, the bins occupied and the overall
//! weight from the most recent draw, so a host can learn the range from
//! one render and then pin a count-domain scale on the next.
//!
//! Binning is done in panel pixel space after projection, so a non-linear
//! projection (polar, …) yields the density of the *projected* points —
//! the same approximation [`ImageGeom`](crate::plot::ImageGeom) makes for
//! data-space extents, and the faithful one for "what lands on this
//! pixel".
//!
//! ## Memoisation
//!
//! The binned image is memoised across draws, keyed on the panel rect and
//! the identity + generation of every scale the draw resolves, so a
//! redraw in which nothing the aggregation reads has changed — the common
//! case in an interactive host that repaints for unrelated reasons —
//! costs a key comparison rather than an O(n) pass. Data edits clear the
//! memo through both mutation paths (`set` → the dirty flag →
//! [`Geom::rebuild_diff_against_previous`]; `update` →
//! [`Geom::invalidate_caches`]), and a scale mutation (zoom, a ramp
//! recolour) misses through the generation counter. The one input the
//! key cannot see is a [`Projection`](crate::plot::projection::Projection)
//! mutated in place — a host that does so must refresh the geom.

use std::sync::Arc;

use crate::brush::{Blob, Image, ImageAlphaType, ImageFormat, Sampling};
use crate::color::Color;
use crate::geometry::Affine;
use crate::plot::value::{DataColumn, Value};
use crate::scene::SceneBuilder;

use super::image::sampling_from_str;
use super::resolve::{
    resolve_color_channel, resolve_number_channel_or, resolve_pick_id, resolve_str_channel_or,
    PositionMap,
};
use super::state::{finalize_state, require_x_and_siblings, GeomState, KeysStrategy};
use super::{BuildableGeom, Channel, ExpectedOutput, Geom, GeomBuilder, GeomContext};

/// Default bin edge in device pixels: one bin per output pixel.
const DEFAULT_BIN_PX: f64 = 1.0;

/// Hard cap on one grid dimension, so an enormous panel at a tiny
/// `"bin_width"` cannot allocate an unbounded grid.
const MAX_GRID_DIM: u32 = 8192;

/// Hard cap on the total bin count. The per-dimension cap alone still
/// permits an 8192² grid — over half a GiB of f64 bins — so the grid is
/// coarsened once the two caps together would exceed this. 16M bins is
/// 128 MiB of accumulators plus 64 MiB of pixels.
const MAX_GRID_CELLS: u64 = 16 * 1024 * 1024;

const CHANNELS: &[(&str, ExpectedOutput)] = &[
    ("x", ExpectedOutput::Numbers),
    ("y", ExpectedOutput::Numbers),
    ("z", ExpectedOutput::Numbers),
    ("weight", ExpectedOutput::Numbers),
    ("fill", ExpectedOutput::Colors),
    ("value", ExpectedOutput::Strings),
    ("transform", ExpectedOutput::Strings),
    ("bin_width", ExpectedOutput::Numbers),
    ("bin_height", ExpectedOutput::Numbers),
    ("sampling", ExpectedOutput::Strings),
    ("opacity", ExpectedOutput::Numbers),
    ("pick_id", ExpectedOutput::Numbers),
];

/// The `"transform"` channel's vocabulary: how bin totals are compressed
/// before normalising to `[0, 1]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CountTransform {
    Linear,
    Sqrt,
    Log,
}

impl CountTransform {
    /// Apply the compression to a non-negative count.
    fn apply(self, c: f64) -> f64 {
        match self {
            CountTransform::Linear => c,
            CountTransform::Sqrt => c.sqrt(),
            CountTransform::Log => c.ln_1p(),
        }
    }
}

/// The `"transform"` channel's string vocabulary. `None` for a name
/// outside it, which falls back to linear.
fn count_transform_from_str(s: &str) -> Option<CountTransform> {
    match s {
        "linear" => Some(CountTransform::Linear),
        "sqrt" => Some(CountTransform::Sqrt),
        "log" => Some(CountTransform::Log),
        _ => None,
    }
}

/// The `"value"` channel's vocabulary: what a bound `"fill"` scale is
/// fed per bin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ValueMode {
    /// Fraction of the densest bin, after `"transform"` — `t ∈ [0, 1]`.
    Density,
    /// The raw bin total. `"transform"` is ignored in this mode.
    Count,
}

/// The `"value"` channel's string vocabulary. `None` for a name outside
/// it, which falls back to density.
fn value_mode_from_str(s: &str) -> Option<ValueMode> {
    match s {
        "density" => Some(ValueMode::Density),
        "count" => Some(ValueMode::Count),
        _ => None,
    }
}

/// A position column read either as a typed f64 slice — the common
/// case, which keeps the binning loop on typed data rather than
/// materialising a `Value` per row — or through the generic per-row
/// accessor for every other column variant.
enum NumColumn<'a> {
    Slice(&'a [f64]),
    Column(&'a DataColumn),
}

impl NumColumn<'_> {
    /// Project row `i` to a `[0, 1]` panel fraction through `pos`.
    fn map(&self, pos: &PositionMap<'_>, i: usize) -> f64 {
        match self {
            NumColumn::Slice(s) => pos.map_number(s[i], 0.0),
            NumColumn::Column(c) => pos.map(&c.get(i), 0.0),
        }
    }
}

/// What the most recent draw observed, reported by
/// [`DensityGeom::last_aggregation`]. A host that wants a count-domain
/// `"fill"` scale (so a colourbar reads in counts) learns the range
/// here after one render and pins the scale's domain on the next.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AggregationSummary {
    /// Grid dimensions in bins: `(width, height)`.
    pub grid: (u32, u32),
    /// Bins holding at least one row's weight.
    pub occupied_bins: usize,
    /// Sum of every weight that landed in the grid.
    pub total_weight: f64,
    /// The densest bin's total. With the default all-ones weights, the
    /// maximum count in any bin.
    pub max_count: f64,
}

/// What a memoised draw is keyed on: the panel the grid was binned
/// against, and the address + generation of every scale the draw
/// resolved (in fixed channel order). A scale mutation bumps its
/// generation; a rebind swaps the scale object, changing its address.
/// Constants carried by channels are absent — they can only change
/// through `set` / `update`, which clear the memo outright.
#[derive(Clone, PartialEq)]
struct MemoKey {
    /// Panel rect as f64 bits: `[x0, y0, x1, y1]`.
    panel: [u64; 4],
    /// `(address, generation)` per resolved scale.
    scales: Vec<(usize, u64)>,
}

/// A vectorised 2D density geom. One image per draw, however many rows.
pub struct DensityGeom {
    pub(crate) state: GeomState,
    /// The last draw's binned image, behind a `RefCell` because `draw`
    /// takes `&self`. Cleared on any data edit; missed on any scale or
    /// panel change.
    cache: std::cell::RefCell<Option<(MemoKey, Image, AggregationSummary)>>,
}

impl DensityGeom {
    /// What the most recent draw observed, or `None` before the first
    /// non-empty draw and after any data edit. Read it to learn the
    /// count range before pinning a count-domain `"fill"` scale.
    pub fn last_aggregation(&self) -> Option<AggregationSummary> {
        self.cache.borrow().as_ref().map(|(_, _, s)| *s)
    }
}

crate::impl_geom_inherents!(DensityGeom);

// ─── BuildableGeom impl ──────────────────────────────────────────────────────

impl BuildableGeom for DensityGeom {
    fn build_from(builder: GeomBuilder<Self>) -> Self {
        let (keys_opt, channels) = builder.into_parts();
        let n = require_x_and_siblings(&channels, &["y"], "DensityGeom");
        let state = finalize_state(
            keys_opt,
            channels,
            n,
            KeysStrategy::PerRow,
            CHANNELS,
            "DensityGeom",
        );
        DensityGeom {
            state,
            cache: std::cell::RefCell::new(None),
        }
    }
}

// ─── Geom impl ───────────────────────────────────────────────────────────────

impl Geom for DensityGeom {
    fn state(&self) -> &GeomState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut GeomState {
        &mut self.state
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn kind(&self) -> Option<&'static str> {
        Some("density")
    }

    fn rebuild_diff_against_previous(&mut self) {
        self.state_mut().rebuild_diff_against_previous();
        *self.cache.borrow_mut() = None;
    }

    fn invalidate_caches(&mut self) {
        *self.cache.borrow_mut() = None;
    }

    fn draw(&self, scene: &mut dyn SceneBuilder, ctx: &GeomContext<'_>) {
        let panel = ctx.panel_rect;
        let panel_w = panel.x1 - panel.x0;
        let panel_h = panel.y1 - panel.y0;
        if panel_w <= 0.0 || panel_h <= 0.0 {
            return;
        }
        let n = self.len();
        if n == 0 {
            return;
        }

        let x_scale_bound = ctx.scale_for("x");
        let y_scale_bound = ctx.scale_for("y");
        let z_scale_bound = ctx.scale_for("z");
        let weight_scale = ctx.scale_for("weight");
        let fill_scale = ctx.scale_for("fill");
        let transform_scale = ctx.scale_for("transform");
        let bin_width_scale = ctx.scale_for("bin_width");
        let bin_height_scale = ctx.scale_for("bin_height");
        let sampling_scale = ctx.scale_for("sampling");
        let opacity_scale = ctx.scale_for("opacity");
        let pick_id_scale = ctx.scale_for("pick_id");

        let channels = &self.state.channels;
        let (x_col, x_scale) = match channels.get("x") {
            Some(Channel::Data(c)) => (c, x_scale_bound),
            Some(Channel::RawData(c)) => (c, None),
            _ => return,
        };
        let (y_col, y_scale) = match channels.get("y") {
            Some(Channel::Data(c)) => (c, y_scale_bound),
            Some(Channel::RawData(c)) => (c, None),
            _ => return,
        };

        let sampling_ch = channels.get("sampling");
        let opacity_ch = channels.get("opacity");
        let pick_id_ch = channels.get("pick_id");

        // ── Memo check. The key covers everything the aggregation reads
        // that a data edit doesn't: the panel the grid is sized to, and
        // every resolved scale's identity + generation. ──
        let key = MemoKey {
            panel: [
                panel.x0.to_bits(),
                panel.y0.to_bits(),
                panel.x1.to_bits(),
                panel.y1.to_bits(),
            ],
            // Sampling and opacity are absent on purpose: they are
            // applied to the cached image after the memo lookup, so a
            // change to either must not force a re-aggregation.
            scales: [
                x_scale_bound,
                y_scale_bound,
                z_scale_bound,
                weight_scale,
                fill_scale,
                ctx.scale_for("value"),
                transform_scale,
                bin_width_scale,
                bin_height_scale,
            ]
            .into_iter()
            .flatten()
            .map(|s| (std::ptr::from_ref(s) as usize, s.generation()))
            .collect(),
        };
        let cached_image = self.cache.borrow();
        let image = match cached_image.as_ref() {
            Some((k, image, _)) if *k == key => image.clone(),
            _ => {
                drop(cached_image);
                match self.aggregate(ctx, &key, panel, (x_col, x_scale), (y_col, y_scale)) {
                    Some(image) => image,
                    None => return,
                }
            }
        };

        let sampling = resolve_str_channel_or(sampling_ch, sampling_scale, 0, "nearest");
        let sampling = sampling_from_str(sampling.as_ref()).unwrap_or(Sampling::Nearest);
        let opacity = resolve_number_channel_or(opacity_ch, opacity_scale, 0, 1.0) as f32;
        let pick_id = resolve_pick_id(pick_id_ch, pick_id_scale, 0);

        // Map image pixel coordinates onto the panel rect.
        let transform = Affine::translate((panel.x0, panel.y0))
            * Affine::scale_non_uniform(
                panel_w / f64::from(image.width),
                panel_h / f64::from(image.height),
            );
        scene.draw_image(&image, transform, sampling, opacity, pick_id);
    }
}

impl DensityGeom {
    /// Bin every row against the panel and paint the colormap, storing
    /// the resulting image in the memo under `key`. `None` when no row
    /// lands in the grid — an empty draw leaves the memo untouched.
    fn aggregate(
        &self,
        ctx: &GeomContext<'_>,
        key: &MemoKey,
        panel: crate::geometry::Rect,
        (x_col, x_scale): (
            &crate::plot::value::DataColumn,
            Option<&crate::plot::scale::Scale>,
        ),
        (y_col, y_scale): (
            &crate::plot::value::DataColumn,
            Option<&crate::plot::scale::Scale>,
        ),
    ) -> Option<Image> {
        let panel_w = panel.x1 - panel.x0;
        let panel_h = panel.y1 - panel.y0;
        let n = self.len();

        let weight_scale = ctx.scale_for("weight");
        let fill_scale = ctx.scale_for("fill");
        let value_scale = ctx.scale_for("value");
        let transform_scale = ctx.scale_for("transform");
        let bin_width_scale = ctx.scale_for("bin_width");
        let bin_height_scale = ctx.scale_for("bin_height");

        let channels = &self.state.channels;
        let weight_ch = channels.get("weight");
        let fill_ch = channels.get("fill");
        let value_ch = channels.get("value");
        let transform_ch = channels.get("transform");
        let bin_width_ch = channels.get("bin_width");
        let bin_height_ch = channels.get("bin_height");

        // ── Grid geometry. Bin edges are device pixels; the grid covers
        // the panel exactly. ──
        let bin_px_w = resolve_number_channel_or(bin_width_ch, bin_width_scale, 0, DEFAULT_BIN_PX);
        let bin_px_h =
            resolve_number_channel_or(bin_height_ch, bin_height_scale, 0, DEFAULT_BIN_PX);
        if !bin_px_w.is_finite() || !bin_px_h.is_finite() || bin_px_w <= 0.0 || bin_px_h <= 0.0 {
            return None;
        }
        let mut grid_w = (panel_w / bin_px_w)
            .ceil()
            .clamp(1.0, f64::from(MAX_GRID_DIM)) as u32;
        let mut grid_h = (panel_h / bin_px_h)
            .ceil()
            .clamp(1.0, f64::from(MAX_GRID_DIM)) as u32;
        // The per-dimension cap bounds each edge, not the allocation:
        // coarsen the grid when the two together exceed the cell cap.
        let cells = u64::from(grid_w) * u64::from(grid_h);
        if cells > MAX_GRID_CELLS {
            let grow = (cells as f64 / MAX_GRID_CELLS as f64).sqrt();
            grid_w = ((f64::from(grid_w) / grow).ceil() as u32).max(1);
            grid_h = ((f64::from(grid_h) / grow).ceil() as u32).max(1);
        }
        let cell_w = panel_w / f64::from(grid_w);
        let cell_h = panel_h / f64::from(grid_h);

        // ── Accumulate. Every row projects to a panel pixel and adds its
        // weight to the bin holding it; rows that resolve to nothing, or
        // land outside the panel, contribute nothing. ──
        let mut bins = vec![0.0_f64; (grid_w * grid_h) as usize];
        let x_pos = PositionMap::new(x_scale);
        let y_pos = PositionMap::new(y_scale);
        let z_scale = ctx.scale_for("z");
        let z_pos = PositionMap::new(z_scale);
        let z_ch = channels.get("z");
        // The fast typed-slice path x and y take, for the one projection
        // that reads a third channel; a constant "z" (or none) resolves
        // per row through the generic helper instead.
        let z_col = match z_ch {
            Some(Channel::Data(DataColumn::F64(v))) => Some(NumColumn::Slice(v)),
            Some(Channel::Data(c)) | Some(Channel::RawData(c)) => Some(NumColumn::Column(c)),
            _ => None,
        };
        let x_col = match x_col {
            DataColumn::F64(v) => NumColumn::Slice(v),
            other => NumColumn::Column(other),
        };
        let y_col = match y_col {
            DataColumn::F64(v) => NumColumn::Slice(v),
            other => NumColumn::Column(other),
        };
        for i in 0..n {
            let x_frac = x_col.map(&x_pos, i);
            let y_frac = y_col.map(&y_pos, i);
            // Ternary's third weight; 0.0 when `"z"` is unbound (the
            // point lands on the a–b edge). Ignored by 2-channel
            // projections.
            let z_frac = match &z_col {
                Some(c) => c.map(&z_pos, i),
                None => resolve_number_channel_or(z_ch, z_scale, i, 0.0),
            };
            if !x_frac.is_finite() || !y_frac.is_finite() || !z_frac.is_finite() {
                continue;
            }
            let (px, py) = ctx
                .projection
                .project_to_panel_px(panel, &[x_frac, y_frac, z_frac]);
            let bx = ((px - panel.x0) / cell_w) as i64;
            let by = ((py - panel.y0) / cell_h) as i64;
            if bx < 0 || by < 0 || bx >= i64::from(grid_w) || by >= i64::from(grid_h) {
                continue;
            }
            let w = resolve_number_channel_or(weight_ch, weight_scale, i, 1.0);
            if !w.is_finite() {
                continue;
            }
            bins[(by as u32 * grid_w + bx as u32) as usize] += w;
        }

        // ── What the grid holds, reported through `last_aggregation`. ──
        let summary = AggregationSummary {
            grid: (grid_w, grid_h),
            occupied_bins: bins.iter().filter(|c| **c > 0.0).count(),
            total_weight: bins.iter().sum(),
            max_count: bins.iter().copied().fold(0.0_f64, f64::max),
        };
        if summary.max_count <= 0.0 {
            return None;
        }

        // ── Normalise. In density mode the maximum transformed total
        // maps to t = 1; empty bins stay transparent whatever the ramp
        // is. Count mode feeds the scale raw totals and skips the
        // transform entirely. ──
        let mode = resolve_str_channel_or(value_ch, value_scale, 0, "density");
        let mode = value_mode_from_str(mode.as_ref()).unwrap_or(ValueMode::Density);
        let transform = resolve_str_channel_or(transform_ch, transform_scale, 0, "linear");
        let transform =
            count_transform_from_str(transform.as_ref()).unwrap_or(CountTransform::Linear);
        let max = transform.apply(summary.max_count);

        // ── Colour. A scale bound to "fill" maps t through its ramp;
        // without one, the constant fill (or the theme's point fill, or
        // black) is the hue of an alpha ramp over t. ──
        let ramp_base = fill_scale.is_none().then(|| {
            resolve_color_channel(fill_ch, None, 0)
                .or_else(|| {
                    ctx.theme
                        .plot
                        .geom
                        .point
                        .fill
                        .as_ref()
                        .map(|tc| tc.resolve(&ctx.theme.palette))
                })
                .unwrap_or(Color::BLACK)
        });

        let mut pixels = vec![0u8; (grid_w * grid_h * 4) as usize];
        for (k, count) in bins.iter().enumerate() {
            if *count <= 0.0 {
                continue;
            }
            // The alpha ramp always tracks relative density; a bound
            // scale sees what the "value" mode says it should.
            let t = transform.apply(*count) / max;
            let color = match fill_scale {
                Some(scale) => {
                    let input = match mode {
                        ValueMode::Density => t,
                        ValueMode::Count => *count,
                    };
                    match scale.map(&Value::Number(input)).as_color() {
                        Some(c) => c,
                        None => continue,
                    }
                }
                None => {
                    let mut c = ramp_base.expect("ramp_base built when no scale is bound");
                    c.components[3] *= t as f32;
                    c
                }
            };
            let [r, g, b, a] = color.to_rgba8().to_u8_array();
            let o = k * 4;
            pixels[o] = r;
            pixels[o + 1] = g;
            pixels[o + 2] = b;
            pixels[o + 3] = a;
        }

        let image = Image {
            data: Blob::new(Arc::new(pixels)),
            format: ImageFormat::Rgba8,
            alpha_type: ImageAlphaType::Alpha,
            width: grid_w,
            height: grid_h,
        };
        *self.cache.borrow_mut() = Some((key.clone(), image.clone(), summary));
        Some(image)
    }
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::Color;
    use crate::geometry::Rect as GeomRect;
    use crate::plot::geom::DirectScaleResolver;
    use crate::plot::scale;
    use crate::scene::recording::{Op, RecordingScene};

    fn shapes() -> crate::shape::ShapeRegistry {
        crate::shape::ShapeRegistry::with_builtins()
    }

    fn ctx<'a>(
        panel: GeomRect,
        registry: &'a crate::shape::ShapeRegistry,
        scales: &'a DirectScaleResolver<'a>,
    ) -> GeomContext<'a> {
        GeomContext::new(panel, 96.0, registry, scales)
    }

    fn blue() -> Color {
        Color::new([0.0, 0.0, 1.0, 1.0])
    }

    /// Draw the geom against a 100×100 panel and return the recorded
    /// image's pixels plus its dimensions, if an image op was emitted.
    fn drawn_image(
        geom: &DensityGeom,
        scales: &DirectScaleResolver,
    ) -> Option<(u32, u32, Vec<u8>)> {
        let shapes = shapes();
        let mut scene = RecordingScene::default();
        geom.draw(
            &mut scene,
            &ctx(GeomRect::new(0.0, 0.0, 100.0, 100.0), &shapes, scales),
        );
        scene.ops.iter().find_map(|op| match op {
            Op::DrawImage { image, .. } => {
                Some((image.width, image.height, image.data.as_ref().to_vec()))
            }
            _ => None,
        })
    }

    /// The RGBA pixel at grid cell `(x, y)`.
    fn pixel(w: u32, pixels: &[u8], x: u32, y: u32) -> [u8; 4] {
        let o = ((y * w + x) * 4) as usize;
        [pixels[o], pixels[o + 1], pixels[o + 2], pixels[o + 3]]
    }

    #[test]
    fn ternary_projection_reads_the_z_channel() {
        // One row at barycentric (1/3, 1/3, 1/3) — the centroid, safely
        // interior: under Ternary the bin it lands in is the one the
        // projection computes with all three slots, not the one a
        // 2-slot call (z = 0) would give.
        let geom = DensityGeom::builder()
            .set("x", vec![1.0_f64])
            .set("y", vec![1.0_f64])
            .set("z", vec![1.0_f64])
            .set("fill", blue())
            .build();
        let scales = DirectScaleResolver::new();
        let shapes = shapes();
        let panel = GeomRect::new(0.0, 0.0, 100.0, 100.0);
        let projection = crate::plot::projection::Projection::ternary();
        let mut scene = RecordingScene::default();
        geom.draw(
            &mut scene,
            &GeomContext::with_projection(panel, 96.0, &shapes, &scales, &projection),
        );
        let (w, pixels) = scene
            .ops
            .iter()
            .find_map(|op| match op {
                Op::DrawImage { image, .. } => Some((image.width, image.data.as_ref().to_vec())),
                _ => None,
            })
            .expect("an image op");
        let bin_of = |channels: &[f64]| {
            let (px, py) = projection.project_to_panel_px(panel, channels);
            (px as u32, py as u32)
        };
        let (bx, by) = bin_of(&[1.0, 1.0, 1.0]);
        let (bx2, by2) = bin_of(&[1.0, 1.0]);
        assert_ne!((bx, by), (bx2, by2), "z must move the bin");
        assert_eq!(pixel(w, &pixels, bx, by)[3], 255);
        assert_eq!(pixel(w, &pixels, bx2, by2)[3], 0);
    }

    #[test]
    fn two_rows_in_one_bin_give_one_fully_opaque_pixel() {
        // No scales bound: raw x/y are panel fractions. 0.50 and 0.505
        // both land in bin 50 of a 100px panel at 1 bin/px.
        let geom = DensityGeom::builder()
            .set("x", vec![0.50_f64, 0.505])
            .set("y", vec![0.50_f64, 0.50])
            .set("fill", blue())
            .build();
        let scales = DirectScaleResolver::new();
        let (w, h, pixels) = drawn_image(&geom, &scales).expect("an image op");
        assert_eq!((w, h), (100, 100));
        assert_eq!(pixel(w, &pixels, 50, 50), [0, 0, 255, 255]);
        // Everything else is transparent.
        let occupied: usize = pixels.chunks(4).filter(|p| p[3] != 0).count();
        assert_eq!(occupied, 1);
    }

    #[test]
    fn linear_transform_scales_alpha_by_relative_count() {
        // One bin holds 4 rows, another 1: the lighter bin sits at
        // t = 0.25 of the alpha ramp.
        let geom = DensityGeom::builder()
            .set("x", vec![0.50_f64, 0.50, 0.50, 0.50, 0.25])
            .set("y", vec![0.50_f64, 0.50, 0.50, 0.50, 0.50])
            .set("fill", blue())
            .build();
        let scales = DirectScaleResolver::new();
        let (w, _, pixels) = drawn_image(&geom, &scales).expect("an image op");
        assert_eq!(pixel(w, &pixels, 50, 50)[3], 255);
        let light = pixel(w, &pixels, 25, 50)[3];
        assert!(
            (63..=64).contains(&light),
            "t = 0.25 → alpha ~64, got {light}"
        );
    }

    #[test]
    fn sqrt_transform_lifts_sparse_bins() {
        // Same 4:1 count ratio; sqrt pulls t up to 1/2.
        let geom = DensityGeom::builder()
            .set("x", vec![0.50_f64, 0.50, 0.50, 0.50, 0.25])
            .set("y", vec![0.50_f64, 0.50, 0.50, 0.50, 0.50])
            .set("fill", blue())
            .set("transform", "sqrt")
            .build();
        let scales = DirectScaleResolver::new();
        let (w, _, pixels) = drawn_image(&geom, &scales).expect("an image op");
        let light = pixel(w, &pixels, 25, 50)[3];
        assert!(
            (127..=128).contains(&light),
            "t = 0.5 → alpha ~128, got {light}"
        );
    }

    #[test]
    fn the_weight_channel_sums_instead_of_counting() {
        // Two rows of weight 1 in one bin, one row of weight 4 in
        // another: the weighted bin is the denser one.
        let geom = DensityGeom::builder()
            .set("x", vec![0.50_f64, 0.50, 0.25])
            .set("y", vec![0.50_f64, 0.50, 0.50])
            .set("weight", vec![1.0_f64, 1.0, 4.0])
            .set("fill", blue())
            .build();
        let scales = DirectScaleResolver::new();
        let (w, _, pixels) = drawn_image(&geom, &scales).expect("an image op");
        assert_eq!(pixel(w, &pixels, 25, 50)[3], 255);
        let light = pixel(w, &pixels, 50, 50)[3];
        assert!(
            (127..=128).contains(&light),
            "t = 0.5 → alpha ~128, got {light}"
        );
    }

    #[test]
    fn a_bound_fill_scale_maps_t_through_its_ramp() {
        // Black → white over [0, 1]: the densest bin comes out white.
        let ramp = scale::continuous(0.0..=1.0).range_colors([Color::BLACK, Color::WHITE]);
        let geom = DensityGeom::builder()
            .set("x", vec![0.50_f64, 0.50, 0.25])
            .set("y", vec![0.50_f64, 0.50, 0.50])
            .build();
        let scales = DirectScaleResolver::new().with("fill", &ramp);
        let (w, _, pixels) = drawn_image(&geom, &scales).expect("an image op");
        assert_eq!(pixel(w, &pixels, 50, 50), [255, 255, 255, 255]);
        // The ramp walks the scale's color space (Oklab by default), so
        // t = 0.5 is a perceptual mid-grey rather than sRGB 128.
        let light = pixel(w, &pixels, 25, 50);
        assert!(
            (60..200).contains(&light[0]),
            "t = 0.5 → a mid grey, got {light:?}"
        );
    }

    #[test]
    fn rows_outside_the_panel_are_dropped() {
        let geom = DensityGeom::builder()
            .set("x", vec![0.50_f64, 1.50, -0.25, f64::NAN])
            .set("y", vec![0.50_f64, 0.50, 0.50, 0.50])
            .set("fill", blue())
            .build();
        let scales = DirectScaleResolver::new();
        let (w, _, pixels) = drawn_image(&geom, &scales).expect("an image op");
        let occupied: usize = pixels.chunks(4).filter(|p| p[3] != 0).count();
        assert_eq!(occupied, 1);
        assert_eq!(pixel(w, &pixels, 50, 50)[3], 255);
    }

    #[test]
    fn all_rows_filtered_draws_nothing() {
        let geom = DensityGeom::builder()
            .set("x", vec![f64::NAN])
            .set("y", vec![0.50_f64])
            .set("fill", blue())
            .build();
        let scales = DirectScaleResolver::new();
        assert!(drawn_image(&geom, &scales).is_none());
    }

    #[test]
    fn coarser_bins_cover_multiple_pixels() {
        // 25px bins on a 100px panel → a 4×4 grid; two points 10px
        // apart share a bin.
        let geom = DensityGeom::builder()
            .set("x", vec![0.50_f64, 0.60])
            .set("y", vec![0.50_f64, 0.50])
            .set("fill", blue())
            .set("bin_width", 25.0_f64)
            .set("bin_height", 25.0_f64)
            .build();
        let scales = DirectScaleResolver::new();
        let (w, h, pixels) = drawn_image(&geom, &scales).expect("an image op");
        assert_eq!((w, h), (4, 4));
        assert_eq!(pixel(w, &pixels, 2, 2), [0, 0, 255, 255]);
        let occupied: usize = pixels.chunks(4).filter(|p| p[3] != 0).count();
        assert_eq!(occupied, 1);
    }
}

#[cfg(test)]
mod memo_tests {
    use super::*;
    use crate::color::Color;
    use crate::geometry::Rect as GeomRect;
    use crate::plot::geom::DirectScaleResolver;
    use crate::plot::scale;
    use crate::scene::recording::{Op, RecordingScene};

    fn shapes() -> crate::shape::ShapeRegistry {
        crate::shape::ShapeRegistry::with_builtins()
    }

    /// Draw against a fresh 100×100-panel context and return the blob id
    /// of the recorded image, if any.
    fn draw_blob_id(geom: &DensityGeom, scales: &DirectScaleResolver) -> Option<u64> {
        let shapes = shapes();
        let ctx = GeomContext::new(GeomRect::new(0.0, 0.0, 100.0, 100.0), 96.0, &shapes, scales);
        let mut scene = RecordingScene::default();
        geom.draw(&mut scene, &ctx);
        scene.ops.iter().find_map(|op| match op {
            Op::DrawImage { image, .. } => Some(image.data.id()),
            _ => None,
        })
    }

    fn geom() -> DensityGeom {
        DensityGeom::builder()
            .set("x", vec![0.5_f64, 0.5, 0.25])
            .set("y", vec![0.5_f64, 0.5, 0.5])
            .set("fill", Color::new([0.0, 0.0, 1.0, 1.0]))
            .build()
    }

    #[test]
    fn an_unchanged_redraw_reuses_the_binned_image() {
        let g = geom();
        let scales = DirectScaleResolver::new();
        let first = draw_blob_id(&g, &scales);
        let second = draw_blob_id(&g, &scales);
        assert!(first.is_some());
        assert_eq!(first, second, "an unchanged redraw should hit the memo");
    }

    #[test]
    fn a_scale_mutation_rebins() {
        let x = scale::continuous(0.0..=1.0);
        let g = geom();
        let scales = DirectScaleResolver::new().with("x", &x);
        let first = draw_blob_id(&g, &scales);
        // Zoom: bumps the scale's generation, which the memo key reads.
        let mut x = x;
        x.set_domain_continuous(0.0, 0.5);
        let scales = DirectScaleResolver::new().with("x", &x);
        let second = draw_blob_id(&g, &scales);
        assert_ne!(first, second, "a scale mutation should miss the memo");
    }

    #[test]
    fn a_draw_time_scale_mutation_still_hits_the_memo() {
        // Opacity and sampling are applied to the cached image after the
        // memo lookup, so mutating a scale bound to either must not
        // force a re-aggregation.
        let opacity = scale::continuous(0.0..=1.0);
        let g = geom();
        let scales = DirectScaleResolver::new().with("opacity", &opacity);
        let first = draw_blob_id(&g, &scales);
        let mut opacity = opacity;
        opacity.set_domain_continuous(0.0, 0.5);
        let scales = DirectScaleResolver::new().with("opacity", &opacity);
        let second = draw_blob_id(&g, &scales);
        assert_eq!(first, second, "an opacity change should not re-aggregate");
    }

    #[test]
    fn a_data_edit_clears_the_memo() {
        let mut g = geom();
        let scales = DirectScaleResolver::new();
        let first = draw_blob_id(&g, &scales);
        g.set("x", vec![0.1_f64, 0.1, 0.9]);
        g.rebuild_diff_against_previous();
        let second = draw_blob_id(&g, &scales);
        assert_ne!(first, second, "a data edit should miss the memo");
    }
}

#[cfg(test)]
mod value_mode_tests {
    use super::*;
    use crate::color::Color;
    use crate::geometry::Rect as GeomRect;
    use crate::plot::geom::DirectScaleResolver;
    use crate::plot::scale;
    use crate::scene::recording::{Op, RecordingScene};

    fn shapes() -> crate::shape::ShapeRegistry {
        crate::shape::ShapeRegistry::with_builtins()
    }

    fn draw_image(geom: &DensityGeom, scales: &DirectScaleResolver) -> Option<(u32, u32, Vec<u8>)> {
        let shapes = shapes();
        let ctx = GeomContext::new(GeomRect::new(0.0, 0.0, 100.0, 100.0), 96.0, &shapes, scales);
        let mut scene = RecordingScene::default();
        geom.draw(&mut scene, &ctx);
        scene.ops.iter().find_map(|op| match op {
            Op::DrawImage { image, .. } => {
                Some((image.width, image.height, image.data.as_ref().to_vec()))
            }
            _ => None,
        })
    }

    fn pixel(w: u32, pixels: &[u8], x: u32, y: u32) -> [u8; 4] {
        let o = ((y * w + x) * 4) as usize;
        [pixels[o], pixels[o + 1], pixels[o + 2], pixels[o + 3]]
    }

    /// Bins of 4 and 1 at (50, 50) and (25, 50).
    fn geom(extra: impl FnOnce(&mut GeomBuilder<DensityGeom>)) -> DensityGeom {
        let mut b = DensityGeom::builder();
        b.set("x", vec![0.50_f64, 0.50, 0.50, 0.50, 0.25])
            .set("y", vec![0.50_f64, 0.50, 0.50, 0.50, 0.50]);
        extra(&mut b);
        b.build()
    }

    #[test]
    fn count_mode_feeds_raw_totals_to_the_scale() {
        // Domain 0..=4 in counts: the 4-bin saturates, the 1-bin sits a
        // quarter of the way up the ramp.
        let ramp = scale::continuous(0.0..=4.0).range_colors([Color::BLACK, Color::WHITE]);
        let g = geom(|b| {
            b.set("value", "count");
        });
        let scales = DirectScaleResolver::new().with("fill", &ramp);
        let (w, _, pixels) = draw_image(&g, &scales).expect("an image op");
        assert_eq!(pixel(w, &pixels, 50, 50), [255, 255, 255, 255]);
        let light = pixel(w, &pixels, 25, 50);
        assert!(
            (20..120).contains(&light[0]),
            "count 1 of 0..=4 → low on the ramp, got {light:?}"
        );
    }

    #[test]
    fn count_mode_ignores_the_transform() {
        // With "log", density mode would feed ln1p(4)/ln1p(4) = 1 for the
        // top bin; count mode must feed the raw 4 either way.
        let ramp = scale::continuous(0.0..=4.0).range_colors([Color::BLACK, Color::WHITE]);
        let g = geom(|b| {
            b.set("value", "count");
            b.set("transform", "log");
        });
        let scales = DirectScaleResolver::new().with("fill", &ramp);
        let (w, _, pixels) = draw_image(&g, &scales).expect("an image op");
        assert_eq!(pixel(w, &pixels, 50, 50), [255, 255, 255, 255]);
    }

    #[test]
    fn count_mode_beyond_the_domain_clamps() {
        // A 4-bin against a 0..=2 domain saturates like a 2-bin would.
        let ramp = scale::continuous(0.0..=2.0).range_colors([Color::BLACK, Color::WHITE]);
        let g = geom(|b| {
            b.set("value", "count");
        });
        let scales = DirectScaleResolver::new().with("fill", &ramp);
        let (w, _, pixels) = draw_image(&g, &scales).expect("an image op");
        assert_eq!(pixel(w, &pixels, 50, 50), [255, 255, 255, 255]);
    }

    #[test]
    fn last_aggregation_reports_the_observed_range() {
        let g = geom(|b| {
            b.set("fill", Color::new([0.0, 0.0, 1.0, 1.0]));
        });
        assert!(g.last_aggregation().is_none(), "nothing drawn yet");
        let scales = DirectScaleResolver::new();
        draw_image(&g, &scales);
        let s = g.last_aggregation().expect("a summary after the draw");
        assert_eq!(s.grid, (100, 100));
        assert_eq!(s.occupied_bins, 2);
        assert_eq!(s.total_weight, 5.0);
        assert_eq!(s.max_count, 4.0);
    }
}
