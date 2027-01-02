//! `PolygonGeom` — vectorised closed polygons drawn at scaled `(x, y)`
//! vertices. Multi-row-per-mark, like LineGeom.
//!
//! The `Keys` column identifies marks: rows sharing a key value belong
//! to the same polygon. Within a mark, the per-row `"ring"` channel
//! buckets rows into separate rings — outer ring + 0+ holes — each
//! emitted as a closed sub-path. The fill rule is **EvenOdd**, so the
//! visual difference between outer and holes falls out of the
//! sub-path arrangement: a sub-path enclosed by another is naturally
//! treated as a hole.
//!
//! Vertices within a ring are connected in source order. Polygons close
//! automatically. Non-finite vertices are skipped (the polygon's
//! remaining vertices still close); rings with fewer than 3 finite
//! vertices are dropped.
//!
//! Channels consumed:
//!
//! - `"x"`, `"y"` — vertex position (required; data; numeric).
//! - `"z"` — third spatial position of each vertex (optional; data;
//!   numeric). Read only by projections that consume a third spatial
//!   channel (Ternary, as the third barycentric weight); ignored
//!   elsewhere.
//! - `"x_offset"`, `"y_offset"`, `"x_band"`, `"y_band"` — per-vertex
//!   offsets / band fractions, applied uniformly to every vertex of
//!   every ring in the mark. The whole polygon translates together;
//!   per-vertex band variation isn't a real use case here.
//! - `"ring"` — per-row ring identifier (any DataColumn variant). Rows
//!   with the same `(key, ring)` value belong to the same ring within
//!   their mark. If unset, every row is in the same ring.
//! - `"fill"`, `"fill_opacity"`, `"stroke"`, `"stroke_opacity"`,
//!   `"linewidth"`, `"linetype"`, `"dash_offset"`, `"cap"`, `"join"` —
//!   per-mark styling, resolved at the mark's first row.
//! - `"expand"` — signed pt offset applied to every ring of the mark
//!   (per-mark; default `0.0`). Positive grows outward, negative
//!   contracts inward; holes are offset in the opposite direction
//!   automatically. Backed by `clipper2`'s Miter-join offset with a
//!   default miter clamp of 4.0. Output may contain more rings than
//!   input (an inward offset can split a "dumbbell") or fewer (a hole
//!   may collapse).
//! - `"corner_radius"` — fillet size in pt applied at each vertex of
//!   every ring after `"expand"` (per-mark; default `0.0`). Maps to
//!   [`CornerRounding::max_cut`](crate::primitives::CornerRounding);
//!   the cut is clamped to half the shorter adjacent edge.
//! - `"angle"` — rotation in **radians** around the mark's centroid
//!   (mean of finite outer-ring vertex positions in panel space),
//!   mathematical CCW. Per-mark; default `0.0`. Holes rotate together
//!   with the outer ring as a rigid body. Applies after expand +
//!   corner rounding (the constructed path is rotated whole).
//! - `"vertex_marker"` — shape name stamped **upright** at every
//!   vertex of every ring (per-vertex; default none). Resolves at each
//!   row of the mark, so it can be data-mapped. Stamps land on the
//!   data vertices — `"expand"` and `"corner_radius"` deform the
//!   outline but never move a stamp.
//! - `"vertex_marker_size"` — marker size in pt (per-vertex; default
//!   3 × the vertex's resolved linewidth). A relative value
//!   (`rel(f)`) multiplies the resolved linewidth.
//! - `"vertex_marker_fill"` / `"vertex_marker_stroke"` — marker
//!   interior / outline colour (per-vertex; both default to the
//!   vertex's resolved stroke colour). A fully transparent fill
//!   leaves an open (hollow) marker; a fully transparent stroke
//!   drops the outline ring.
//! - `"vertex_marker_buffer"` — clearance in pt beyond the marker's
//!   own extent (per-vertex; default `0.0`). Trims the **stroke ring
//!   only** — the fill is emitted from the untrimmed rings — by
//!   buffer + extent of arc length on both sides of the vertex, the
//!   additive rule `clip_start_radius` follows for endpoint markers.
//!   Trims cut across the ring seam when the vertex is the ring's
//!   first, leave each surviving sub-run open, apply before corner
//!   rounding, and require `"expand" = 0` (an offset outline no
//!   longer passes through the data vertices, so there is nothing
//!   coherent to trim).
//!
//! Order matters: `"expand"` is applied **before** `"corner_radius"`.
//! Offsetting an already-filleted polygon would treat the existing
//! arcs as polylines and bake them into the new outline; rounding the
//! offset result is what users typically want ("inset by 4pt, then
//! round the result").

use crate::color::Color;
use crate::geometry::{Affine, Point};
#[cfg(test)]
use crate::path::FillRule;
use crate::plot::scale::Scale;
use crate::plot::value::DataColumn;
use crate::primitives::{
    polygon_ribbon_full, polyline_ribbon_full, round_corners, CornerRounding, RibbonOptions,
};
use crate::scene::SceneBuilder;

use super::marks::group_rows_by_key;
use super::outline::{
    draw_polygon_fill_and_stroke, emit_dashed_ribbon, expand_polygons, PolygonSpec,
};
use super::project::{project_and_densify_one, PathOptions, PathVertex, VertexAttrs};
use super::resolve::{
    brush_override_alpha, channel_color_space, channel_varies_across, draw_stroke_with_linetype,
    emit_vertex_marker, offset_px, override_alpha, pt_to_px, resolve_angle_channel,
    resolve_brush_channel_or_theme, resolve_cap_channel, resolve_color_channel,
    resolve_color_channel_or_theme, resolve_join_channel, resolve_linetype_channel,
    resolve_number_channel, resolve_number_channel_or, resolve_pick_id, resolve_vertex_marker,
    ChannelBind, PositionMap, VertexMarkerChannels, VertexMarkerScales,
};
use super::state::{finalize_state, require_x_and_siblings, GeomState, KeysStrategy};
use super::{BuildableGeom, Channel, ExpectedOutput, Geom, GeomBuilder, GeomContext, Keys};

// ─── Defaults ────────────────────────────────────────────────────────────────

// Style defaults (linewidth, cap, join) live on `theme.plot.geom.polygon`.
/// Miter clamp ratio passed to Clipper2 for `"expand"` offsets. Matches
/// SVG's default `stroke-miterlimit`. Not user-configurable; drop to
/// `primitives::offset_polygon` directly if a different clamp is needed.
const MITER_LIMIT: f64 = 4.0;

const CHANNELS: &[(&str, ExpectedOutput)] = &[
    ("x", ExpectedOutput::Numbers),
    ("y", ExpectedOutput::Numbers),
    ("z", ExpectedOutput::Numbers),
    ("x_offset", ExpectedOutput::Numbers),
    ("y_offset", ExpectedOutput::Numbers),
    ("x_band", ExpectedOutput::Numbers),
    ("y_band", ExpectedOutput::Numbers),
    ("ring", ExpectedOutput::Any),
    ("fill", ExpectedOutput::Fills),
    ("stroke", ExpectedOutput::Colors),
    ("fill_opacity", ExpectedOutput::Numbers),
    ("stroke_opacity", ExpectedOutput::Numbers),
    ("linewidth", ExpectedOutput::Numbers),
    ("linetype", ExpectedOutput::Linetypes),
    ("dash_offset", ExpectedOutput::Numbers),
    ("cap", ExpectedOutput::Strings),
    ("join", ExpectedOutput::Strings),
    ("expand", ExpectedOutput::Numbers),
    ("corner_radius", ExpectedOutput::Numbers),
    ("corner_max_angle", ExpectedOutput::Numbers),
    ("angle", ExpectedOutput::Numbers),
    ("pick_id", ExpectedOutput::Numbers),
    ("vertex_marker", ExpectedOutput::Strings),
    ("vertex_marker_size", ExpectedOutput::Numbers),
    ("vertex_marker_fill", ExpectedOutput::Colors),
    ("vertex_marker_stroke", ExpectedOutput::Colors),
    ("vertex_marker_buffer", ExpectedOutput::Numbers),
];

// ─── PolygonGeom ─────────────────────────────────────────────────────────────

/// A vectorised polygon geom. Multi-row-per-mark; supports holes via
/// the `"ring"` channel.
pub struct PolygonGeom {
    pub(crate) state: GeomState,
    /// Cached mark layout — rebuilt by `rebuild_diff_against_previous`
    /// or lazily inside `draw` if no diff has been triggered yet.
    pub(crate) marks: Vec<PolygonMarkSlot>,
}

/// One mark in the geom — a polygon composed of N rings, each composed
/// of M rows. Sub-paths within a mark are fill-rule-combined (EvenOdd).
#[derive(Clone, Debug)]
pub(crate) struct PolygonMarkSlot {
    /// First-appearance row index of this mark's key. Used to resolve
    /// per-mark channels.
    pub(crate) first_row: usize,
    /// One entry per ring, in first-appearance order of ring value.
    pub(crate) rings: Vec<Vec<usize>>,
}

crate::impl_geom_inherents_grouped!(PolygonGeom);

impl PolygonGeom {
    /// Build the mark layout from the current keys + ring columns.
    pub(crate) fn build_marks(&self) -> Vec<PolygonMarkSlot> {
        let ring_ch = self.state.channels.get("ring");
        match &self.state.keys {
            Keys::Positional(n) => (0..*n)
                .map(|i| PolygonMarkSlot {
                    first_row: i,
                    rings: vec![vec![i]],
                })
                .collect(),
            Keys::Explicit(col) => build_marks_from_columns(col, ring_ch),
        }
    }
}

/// Bucket rows first by mark (key value), then within each mark bucket
/// by ring value. Order is first-appearance order at both levels.
pub(crate) fn build_marks_from_columns(
    keys: &DataColumn,
    ring_ch: Option<&Channel>,
) -> Vec<PolygonMarkSlot> {
    let ring_data = match ring_ch {
        Some(Channel::Data(col)) | Some(Channel::RawData(col)) => Some(col),
        _ => None, // unset OR constant → all rows in one ring
    };
    let rows: Vec<usize> = (0..keys.len()).collect();
    group_rows_by_key(keys, &rows)
        .into_iter()
        .map(|(first_row, rows)| PolygonMarkSlot {
            first_row,
            rings: bucket_rows_by_ring(&rows, ring_data),
        })
        .collect()
}

/// Bucket a mark's rows by ring value, in first-appearance order.
/// When `ring_col` is None, returns a single ring containing all rows.
fn bucket_rows_by_ring(rows: &[usize], ring_col: Option<&DataColumn>) -> Vec<Vec<usize>> {
    match ring_col {
        None => vec![rows.to_vec()],
        Some(col) => group_rows_by_key(col, rows)
            .into_iter()
            .map(|(_, rows)| rows)
            .collect(),
    }
}

// ─── BuildableGeom impl ──────────────────────────────────────────────────────

impl BuildableGeom for PolygonGeom {
    fn build_from(builder: GeomBuilder<Self>) -> Self {
        let (keys_opt, channels) = builder.into_parts();
        let n = require_x_and_siblings(&channels, &["y"], "PolygonGeom");
        let state = finalize_state(
            keys_opt,
            channels,
            n,
            KeysStrategy::OneMark,
            CHANNELS,
            "PolygonGeom",
        );
        PolygonGeom {
            state,
            marks: Vec::new(),
        }
    }
}

// ─── Draw-time channel/scale bundle ──────────────────────────────────────────

/// Channel + scale references for one `PolygonGeom::draw` call. Built
/// once at the top of `draw`, then threaded into [`draw_one_polygon_mark`].
#[derive(Clone, Copy)]
struct PolygonDrawCtx<'a> {
    x_col: &'a DataColumn,
    y_col: &'a DataColumn,
    x_scale: Option<&'a Scale>,
    y_scale: Option<&'a Scale>,
    /// Third spatial channel, read only by projections whose arity
    /// reaches it (Ternary); `None` when the geom carries no `"z"`.
    z_col: Option<&'a DataColumn>,
    z_scale: Option<&'a Scale>,
    x_offset: ChannelBind<'a>,
    y_offset: ChannelBind<'a>,
    x_band: ChannelBind<'a>,
    y_band: ChannelBind<'a>,
    fill: ChannelBind<'a>,
    stroke: ChannelBind<'a>,
    fill_opacity: ChannelBind<'a>,
    stroke_opacity: ChannelBind<'a>,
    linewidth: ChannelBind<'a>,
    linetype: ChannelBind<'a>,
    dash_offset: ChannelBind<'a>,
    cap: ChannelBind<'a>,
    join: ChannelBind<'a>,
    pick_id: ChannelBind<'a>,
    expand: ChannelBind<'a>,
    corner_radius: ChannelBind<'a>,
    corner_max_angle: ChannelBind<'a>,
    angle: ChannelBind<'a>,
    /// The per-vertex marker surface, resolved per source row.
    vmarker_ch: VertexMarkerChannels<'a>,
    vmarker_sc: VertexMarkerScales<'a>,
}

impl<'a> PolygonDrawCtx<'a> {
    /// Resolve `x`/`y` columns + scales and look up every per-mark
    /// channel by name. Returns `None` when `x` or `y` is missing or
    /// non-positional.
    fn build(
        channels: &'a std::collections::HashMap<String, Channel>,
        ctx: &'a GeomContext<'a>,
    ) -> Option<Self> {
        let (x_col, x_scale) = match channels.get("x")? {
            Channel::Data(c) => (c, ctx.scale_for("x")),
            Channel::RawData(c) => (c, None),
            _ => return None,
        };
        let (y_col, y_scale) = match channels.get("y")? {
            Channel::Data(c) => (c, ctx.scale_for("y")),
            Channel::RawData(c) => (c, None),
            _ => return None,
        };
        let (z_col, z_scale) = match channels.get("z") {
            Some(Channel::Data(c)) => (Some(c), ctx.scale_for("z")),
            Some(Channel::RawData(c)) => (Some(c), None),
            _ => (None, None),
        };
        let b = |name: &str| ChannelBind::from_ctx(channels, ctx, name);
        Some(Self {
            x_col,
            y_col,
            x_scale,
            y_scale,
            z_col,
            z_scale,
            x_offset: b("x_offset"),
            y_offset: b("y_offset"),
            x_band: b("x_band"),
            y_band: b("y_band"),
            fill: b("fill"),
            stroke: b("stroke"),
            fill_opacity: b("fill_opacity"),
            stroke_opacity: b("stroke_opacity"),
            linewidth: b("linewidth"),
            linetype: b("linetype"),
            dash_offset: b("dash_offset"),
            cap: b("cap"),
            join: b("join"),
            pick_id: b("pick_id"),
            expand: b("expand"),
            corner_radius: b("corner_radius"),
            corner_max_angle: b("corner_max_angle"),
            angle: b("angle"),
            vmarker_ch: VertexMarkerChannels::from_map(channels),
            vmarker_sc: VertexMarkerScales::from_ctx(ctx),
        })
    }
}

// ─── Geom impl ───────────────────────────────────────────────────────────────

impl Geom for PolygonGeom {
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
        Some("polygon")
    }

    fn mark_count(&self) -> usize {
        if self.marks.is_empty() && !self.is_empty() {
            return self.build_marks().len();
        }
        self.marks.len()
    }

    /// Override: drop the cached mark layout when state rotates.
    fn invalidate_caches(&mut self) {
        self.marks.clear();
    }

    fn rebuild_diff_against_previous(&mut self) {
        if !self.state.dirty {
            return;
        }
        let next_marks = self.build_marks();
        let prev_marks = match &self.state.prev_keys {
            Keys::Explicit(col) if !col.is_empty() => {
                let prev_ring = self.state.prev_channels.get("ring");
                build_marks_from_columns(col, prev_ring)
            }
            _ => Vec::new(),
        };
        let first_rows =
            |ms: &[PolygonMarkSlot]| -> Vec<usize> { ms.iter().map(|m| m.first_row).collect() };
        self.state.rebuild_grouped_diff(
            &first_rows(&prev_marks),
            &first_rows(&next_marks),
            "PolygonGeom",
        );
        self.marks = next_marks;
    }

    fn draw(&self, scene: &mut dyn SceneBuilder, ctx: &GeomContext<'_>) {
        let panel = ctx.panel_rect;
        let panel_w = panel.x1 - panel.x0;
        let panel_h = panel.y1 - panel.y0;
        if panel_w <= 0.0 || panel_h <= 0.0 {
            return;
        }

        let owned_marks;
        let marks: &[PolygonMarkSlot] = if self.marks.is_empty() && !self.is_empty() {
            owned_marks = self.build_marks();
            &owned_marks
        } else {
            &self.marks
        };
        if marks.is_empty() {
            return;
        }

        let dc = match PolygonDrawCtx::build(&self.state.channels, ctx) {
            Some(dc) => dc,
            None => return,
        };

        for mark in marks.iter() {
            draw_one_polygon_mark(scene, ctx, dc, mark);
        }
    }
}

/// Render a single polygon mark — multi-ring contour assembly with
/// per-vertex projection, optional inset / corner rounding, fill +
/// stroke + optional gradient mesh. Each mark is independent; the
/// caller iterates.
fn draw_one_polygon_mark(
    scene: &mut dyn SceneBuilder,
    ctx: &GeomContext<'_>,
    dc: PolygonDrawCtx<'_>,
    mark: &PolygonMarkSlot,
) {
    let PolygonDrawCtx {
        x_col,
        y_col,
        x_scale,
        y_scale,
        x_offset:
            ChannelBind {
                ch: x_offset_ch,
                scale: x_offset_scale,
            },
        y_offset:
            ChannelBind {
                ch: y_offset_ch,
                scale: y_offset_scale,
            },
        x_band: ChannelBind {
            ch: x_band_ch,
            scale: x_band_scale,
        },
        y_band: ChannelBind {
            ch: y_band_ch,
            scale: y_band_scale,
        },
        fill: ChannelBind {
            ch: fill_ch,
            scale: fill_scale,
        },
        stroke: ChannelBind {
            ch: stroke_ch,
            scale: stroke_scale,
        },
        fill_opacity:
            ChannelBind {
                ch: fill_opacity_ch,
                scale: fill_opacity_scale,
            },
        stroke_opacity:
            ChannelBind {
                ch: stroke_opacity_ch,
                scale: stroke_opacity_scale,
            },
        linewidth:
            ChannelBind {
                ch: linewidth_ch,
                scale: linewidth_scale,
            },
        linetype:
            ChannelBind {
                ch: linetype_ch,
                scale: linetype_scale,
            },
        dash_offset:
            ChannelBind {
                ch: dash_offset_ch,
                scale: dash_offset_scale,
            },
        cap: ChannelBind {
            ch: cap_ch,
            scale: cap_scale,
        },
        join: ChannelBind {
            ch: join_ch,
            scale: join_scale,
        },
        pick_id:
            ChannelBind {
                ch: pick_id_ch,
                scale: pick_id_scale,
            },
        expand: ChannelBind {
            ch: expand_ch,
            scale: expand_scale,
        },
        corner_radius:
            ChannelBind {
                ch: corner_radius_ch,
                scale: corner_radius_scale,
            },
        corner_max_angle:
            ChannelBind {
                ch: corner_max_angle_ch,
                scale: corner_max_angle_scale,
            },
        angle: ChannelBind {
            ch: angle_ch,
            scale: angle_scale,
        },
        vmarker_ch,
        vmarker_sc,
        z_col,
        z_scale,
    } = dc;

    // Prepared position scales: transform constants resolved once per
    // mark rather than once per row.
    let x_pos = PositionMap::new(x_scale);
    let y_pos = PositionMap::new(y_scale);
    let z_pos = PositionMap::new(z_scale);

    let i0 = mark.first_row;

    let fill_brush = brush_override_alpha(
        resolve_brush_channel_or_theme(
            fill_ch,
            fill_scale,
            i0,
            ctx.theme
                .plot
                .geom
                .polygon
                .fill
                .as_ref()
                .map(|tc| tc.resolve(&ctx.theme.palette)),
        ),
        resolve_number_channel(fill_opacity_ch, fill_opacity_scale, i0),
    );
    let stroke_color = override_alpha(
        resolve_color_channel_or_theme(
            stroke_ch,
            stroke_scale,
            i0,
            ctx.theme
                .plot
                .geom
                .polygon
                .stroke
                .as_ref()
                .map(|tc| tc.resolve(&ctx.theme.palette)),
        ),
        resolve_number_channel(stroke_opacity_ch, stroke_opacity_scale, i0),
    );
    if fill_brush.is_none() && stroke_color.is_none() {
        return;
    }

    // Resolve per-mark expand + corner_radius once.
    let expand_pt = resolve_number_channel_or(expand_ch, expand_scale, i0, 0.0);
    let expand_px = pt_to_px(expand_pt, ctx.dpi);
    let corner_radius_pt =
        resolve_number_channel_or(corner_radius_ch, corner_radius_scale, i0, 0.0);
    let corner_radius_px = pt_to_px(corner_radius_pt, ctx.dpi);
    let corner_max_angle_deg = resolve_number_channel_or(
        corner_max_angle_ch,
        corner_max_angle_scale,
        i0,
        f64::INFINITY,
    );

    // ── Ribbon-mode decision (Phase E.5). Upgrade the outline
    // stroke to a per-vertex tessellated mesh per ring when
    // `linewidth` or `stroke` varies within the mark. Gated to
    // no `expand` + no corner rounding, since those produce
    // non-polyline outputs that don't fit the ribbon primitive.
    // A non-solid linetype is walked dash-by-dash around the ring,
    // each dash its own mesh; the seam at the ring's first vertex
    // is left visible. The fill emission is unaffected.
    let dash_pattern = resolve_linetype_channel(linetype_ch, linetype_scale, i0);
    let all_rows: Vec<usize> = mark.rings.iter().flatten().copied().collect();
    let linewidth_varies = channel_varies_across(linewidth_ch, linewidth_scale, &all_rows);
    let stroke_varies = channel_varies_across(stroke_ch, stroke_scale, &all_rows)
        || channel_varies_across(stroke_opacity_ch, stroke_opacity_scale, &all_rows);
    let ribbon_mode = stroke_color.is_some()
        && expand_pt == 0.0
        && corner_radius_pt == 0.0
        && (linewidth_varies || stroke_varies);

    // First pass: build vertex sequences for every ring.
    // Under non-linear projections, edges between consecutive
    // vertices are densified so polygon outlines follow the
    // projected geodesic. The closing edge (last → first) is
    // densified too, through the seam-aware
    // `interpolate_closing_segment`.
    //
    // In ribbon mode, co-build per-ring `widths` and `colors`
    // alongside `points`, lerping each interior-sample attr at
    // the channel-space `t` the projection reports.
    let mut rings_pts: Vec<Vec<Point>> = Vec::with_capacity(mark.rings.len());
    let mut rings_widths: Vec<Vec<f64>> = if ribbon_mode {
        Vec::with_capacity(mark.rings.len())
    } else {
        Vec::new()
    };
    let mut rings_colors: Vec<Vec<Color>> = if ribbon_mode {
        Vec::with_capacity(mark.rings.len())
    } else {
        Vec::new()
    };
    let fallback_stroke = stroke_color.unwrap_or_else(|| Color::new([0.0, 0.0, 0.0, 1.0]));
    let stroke_space = channel_color_space(stroke_scale);
    let vm_active = vmarker_ch.is_bound();
    let opts = PathOptions::ring(3).with_color_space(stroke_space);
    let opts = if vm_active {
        // Vertex-marker stamping needs to find each surviving source
        // vertex in the densified ring.
        opts.with_source_tracking()
    } else {
        opts
    };
    let mut rings_source: Vec<Vec<(usize, usize)>> = Vec::new();
    let mut stamp_pts: Vec<Vec<Point>> = Vec::new();
    // Indices into `mark.rings` of the rings that survived projection,
    // parallel to `rings_source` / `stamp_pts`: a ring that drops out
    // (fewer than 3 finite vertices) must not shift the per-ring
    // marker specs off their rows.
    let mut vm_rings: Vec<usize> = Vec::new();
    for (ri, ring) in mark.rings.iter().enumerate() {
        let run = project_and_densify_one(ctx, ring.len(), &opts, |k| {
            let i = ring[k];
            let x_band = resolve_number_channel_or(x_band_ch, x_band_scale, i, 0.0);
            let y_band = resolve_number_channel_or(y_band_ch, y_band_scale, i, 0.0);
            let attrs = ribbon_mode.then(|| {
                let w_pt = resolve_number_channel_or(
                    linewidth_ch,
                    linewidth_scale,
                    i,
                    ctx.theme
                        .plot
                        .geom
                        .polygon
                        .linewidth_pt
                        .unwrap_or(crate::plot::theme::DEFAULT_LINEWIDTH_PT),
                );
                VertexAttrs {
                    // Clamp so a scale range reaching below zero pinches
                    // the ribbon shut instead of flipping its shoulders.
                    half_width_px: (pt_to_px(w_pt, ctx.dpi) * 0.5).max(0.0),
                    color: override_alpha(
                        resolve_color_channel(stroke_ch, stroke_scale, i),
                        resolve_number_channel(stroke_opacity_ch, stroke_opacity_scale, i),
                    )
                    .unwrap_or(fallback_stroke),
                }
            });
            PathVertex {
                frac: [
                    x_pos.map(&x_col.get(i), x_band),
                    y_pos.map(&y_col.get(i), y_band),
                    // Ternary's third weight; 0.0 when the geom carries
                    // no `"z"` (the vertex lands on the a–b edge).
                    z_col.map_or(0.0, |c| z_pos.map(&c.get(i), 0.0)),
                ],
                offset_px: (
                    offset_px(x_offset_ch, x_offset_scale, i, ctx.dpi),
                    offset_px(y_offset_ch, y_offset_scale, i, ctx.dpi),
                ),
                attrs,
            }
        });
        if !run.points.is_empty() {
            if vm_active {
                // Stamp positions are the data vertices, captured
                // before `expand` / corner rounding deform the rings.
                stamp_pts.push(run.source.iter().map(|&(pi, _)| run.points[pi]).collect());
                rings_source.push(run.source);
                vm_rings.push(ri);
            }
            rings_pts.push(run.points);
            if ribbon_mode {
                rings_widths.push(run.widths);
                rings_colors.push(run.colors);
            }
        }
    }
    if rings_pts.is_empty() {
        return;
    }

    // Rotation pivot: outer-ring centroid in panel space, computed
    // from raw vertex positions before `expand` / corner rounding
    // so the pivot tracks the user-supplied data even when the
    // outline is deformed by the offset pass.
    let angle = resolve_angle_channel(angle_ch, angle_scale, i0);
    let xform = if angle == 0.0 || rings_pts.is_empty() {
        Affine::IDENTITY
    } else {
        let outer = &rings_pts[0];
        let n_pts = outer.len() as f64;
        let cx = outer.iter().map(|p| p.x).sum::<f64>() / n_pts;
        let cy = outer.iter().map(|p| p.y).sum::<f64>() / n_pts;
        Affine::rotate_about(-angle, Point::new(cx, cy))
    };

    // Order is fixed: expand first, then corner rounding. Insetting
    // a polygon with already-filleted corners produces an inset
    // path whose old fillets are now lines plus a fresh inset
    // shape with sharp corners — visually wrong. Offsetting first
    // and rounding the offset rings gives the intuitive result.
    let offset_rings = expand_polygons(rings_pts, None, expand_px, MITER_LIMIT);
    if offset_rings.iter().all(|r| r.len() < 3) {
        return;
    }

    let pick = resolve_pick_id(pick_id_ch, pick_id_scale, i0);
    let linewidth_pt = resolve_number_channel_or(
        linewidth_ch,
        linewidth_scale,
        i0,
        ctx.theme
            .plot
            .geom
            .polygon
            .linewidth_pt
            .unwrap_or(crate::plot::theme::DEFAULT_LINEWIDTH_PT),
    );
    let dash_offset_pt = resolve_number_channel_or(dash_offset_ch, dash_offset_scale, i0, 0.0);
    let cap = resolve_cap_channel(cap_ch, cap_scale, i0, ctx.theme.plot.geom.polygon.cap);
    let join = resolve_join_channel(join_ch, join_scale, i0, ctx.theme.plot.geom.polygon.join);
    let corner_rounding = (corner_radius_px > 0.0).then_some(CornerRounding {
        max_cut: corner_radius_px,
        max_angle_deg: corner_max_angle_deg,
    });

    // ── Per-vertex markers, resolved per source row of each ring. ──
    // In ribbon mode the vertex's own linewidth / stroke colour drive
    // the marker's size default, fill fallback and outline width;
    // otherwise the mark's resolved values do.
    let ring_vmarkers: Vec<Vec<Option<super::resolve::VertexMarkerSpec>>> = if vm_active {
        vm_rings
            .iter()
            .map(|&ri| {
                let ring = &mark.rings[ri];
                (0..ring.len())
                    .map(|k| {
                        let i = ring[k];
                        let (lw_pt, col) = if ribbon_mode {
                            (
                                resolve_number_channel_or(
                                    linewidth_ch,
                                    linewidth_scale,
                                    i,
                                    ctx.theme
                                        .plot
                                        .geom
                                        .polygon
                                        .linewidth_pt
                                        .unwrap_or(crate::plot::theme::DEFAULT_LINEWIDTH_PT),
                                ),
                                override_alpha(
                                    resolve_color_channel(stroke_ch, stroke_scale, i),
                                    resolve_number_channel(
                                        stroke_opacity_ch,
                                        stroke_opacity_scale,
                                        i,
                                    ),
                                )
                                .unwrap_or(fallback_stroke),
                            )
                        } else {
                            (linewidth_pt, stroke_color.unwrap_or(fallback_stroke))
                        };
                        resolve_vertex_marker(&vmarker_ch, &vmarker_sc, i, lw_pt, col, ctx.shapes)
                    })
                    .collect()
            })
            .collect()
    } else {
        Vec::new()
    };

    // Arc-length trim radii around each ring's buffered vertices,
    // keyed by position in the densified ring points. Buffering
    // requires no `expand`: an offset outline doesn't pass through
    // the data vertices, so there is nothing coherent to trim.
    let ring_cuts: Vec<Vec<(usize, f64)>> = if vm_active && expand_pt == 0.0 {
        rings_source
            .iter()
            .zip(&ring_vmarkers)
            .map(|(src, vms)| {
                src.iter()
                    .filter_map(|&(pi, k)| {
                        vms[k].as_ref().and_then(|m| {
                            (m.buffer_pt > 0.0).then_some((pi, pt_to_px(m.buffer_pt, ctx.dpi)))
                        })
                    })
                    .collect()
            })
            .collect()
    } else {
        Vec::new()
    };
    let trims_active = stroke_color.is_some() && ring_cuts.iter().any(|c| !c.is_empty());

    // The shared helper emits the EvenOdd fill (when bound) and the
    // closed stroke (when bound). Ribbon mode replaces the closed
    // stroke with a per-ring mesh, so we suppress the helper's stroke
    // in that case and emit the mesh below. Vertex-marker buffering
    // also suppresses it: the trimmed stroke is emitted per sub-run
    // below, open, while the fill still comes from the untrimmed
    // rings here.
    let spec = PolygonSpec {
        fill_brush,
        stroke_color: if ribbon_mode || trims_active {
            None
        } else {
            stroke_color
        },
        linewidth_pt,
        dash_pattern: dash_pattern.clone(),
        dash_offset_pt,
        cap,
        join,
        corner_rounding,
        marker_fill: stroke_color.unwrap_or(Color::new([0.0, 0.0, 0.0, 1.0])),
        xform,
        pick,
    };
    draw_polygon_fill_and_stroke(scene, ctx, &offset_rings, &spec);

    // Trimmed stroke, one open sub-run per surviving stretch of ring.
    // Trims apply before corner rounding so a fillet never bridges a
    // buffer gap; each sub-run restarts the dash phase.
    if trims_active && !ribbon_mode {
        let linewidth_px = pt_to_px(linewidth_pt, ctx.dpi);
        if linewidth_px.is_finite() && linewidth_px > 0.0 {
            let sc = stroke_color.unwrap_or(fallback_stroke);
            for (r, ring) in offset_rings.iter().enumerate() {
                if ring.len() < 3 || r >= ring_cuts.len() {
                    continue;
                }
                for sub in crate::primitives::clip_polyline_interior(ring, &ring_cuts[r], true) {
                    if sub.len() < 2 {
                        continue;
                    }
                    let path = if let Some(rounding) = corner_rounding {
                        round_corners(&sub, false, rounding)
                    } else {
                        crate::primitives::polyline(&sub, Default::default())
                    };
                    draw_stroke_with_linetype(
                        scene,
                        &path,
                        /* closed */ false,
                        sc,
                        spec.marker_fill,
                        linewidth_px,
                        cap,
                        join,
                        &dash_pattern,
                        dash_offset_pt,
                        xform,
                        pick,
                        ctx.shapes,
                        ctx.theme
                            .plot
                            .geom
                            .point
                            .marker_outline_pt
                            .unwrap_or(crate::plot::theme::DEFAULT_MARKER_OUTLINE_PT),
                        ctx.dpi,
                    );
                }
            }
        }
    }

    // The per-ring widths carry the outline's thickness in ribbon
    // mode, so the per-mark `linewidth` value has no say here — a zero
    // at the mark's first row is a pinch point, not an empty outline.
    if ribbon_mode {
        let opts = RibbonOptions {
            half_width: 0.0,
            cap,
            join,
            miter_limit: MITER_LIMIT,
            ..Default::default()
        };
        for (r, ring) in offset_rings.iter().enumerate() {
            if ring.len() < 3 {
                continue;
            }
            let widths = &rings_widths[r];
            let colors = &rings_colors[r];
            // Vertex-marker buffering splits the ring into open
            // sub-runs, each meshed or dash-walked on its own.
            let sub_runs: Vec<(Vec<Point>, Vec<f64>, Vec<Color>)> =
                if trims_active && r < ring_cuts.len() && !ring_cuts[r].is_empty() {
                    crate::primitives::clip_polyline_interior_with_attrs(
                        ring,
                        widths,
                        colors,
                        &ring_cuts[r],
                        true,
                        stroke_space,
                    )
                } else {
                    vec![(ring.clone(), widths.clone(), colors.clone())]
                };
            for (sub_pts, sub_widths, sub_colors) in &sub_runs {
                if sub_pts.len() < 2 {
                    continue;
                }
                if dash_pattern.is_empty() {
                    if sub_runs.len() == 1 {
                        let mesh =
                            polygon_ribbon_full(sub_pts, Some(sub_colors), Some(sub_widths), &opts);
                        scene.draw_mesh(&mesh, xform, pick);
                    } else {
                        // Trimmed sub-runs are open; the ring mesh
                        // would close across the buffer gap.
                        let mesh = polyline_ribbon_full(
                            sub_pts,
                            Some(sub_colors),
                            Some(sub_widths),
                            &opts,
                        );
                        scene.draw_mesh(&mesh, xform, pick);
                    }
                } else {
                    // Closed-ring dash walk: the pattern runs around
                    // the perimeter with no gap distribution, so there
                    // is a seam. Start the walk at the thinnest
                    // vertex, where the seam is least visible. A
                    // trimmed sub-run is open already and walks from
                    // its own start.
                    let (mut closed_pts, mut closed_widths, mut closed_colors) =
                        if sub_runs.len() == 1 {
                            let start = sub_widths
                                .iter()
                                .enumerate()
                                .min_by(|(_, a), (_, b)| a.total_cmp(b))
                                .map(|(i, _)| i)
                                .unwrap_or(0);
                            let mut pts: Vec<Point> = sub_pts[start..].to_vec();
                            pts.extend_from_slice(&sub_pts[..start]);
                            let mut ws: Vec<f64> = sub_widths[start..].to_vec();
                            ws.extend_from_slice(&sub_widths[..start]);
                            let mut cs: Vec<Color> = sub_colors[start..].to_vec();
                            cs.extend_from_slice(&sub_colors[..start]);
                            (pts, ws, cs)
                        } else {
                            (sub_pts.clone(), sub_widths.clone(), sub_colors.clone())
                        };
                    closed_pts.push(closed_pts[0]);
                    closed_widths.push(closed_widths[0]);
                    closed_colors.push(closed_colors[0]);
                    emit_dashed_ribbon(
                        scene,
                        ctx.shapes,
                        ctx.dpi,
                        ctx.theme
                            .plot
                            .geom
                            .point
                            .marker_outline_pt
                            .unwrap_or(crate::plot::theme::DEFAULT_MARKER_OUTLINE_PT),
                        &closed_pts,
                        &closed_widths,
                        &closed_colors,
                        stroke_space,
                        &dash_pattern,
                        pt_to_px(dash_offset_pt, ctx.dpi),
                        cap,
                        join,
                        xform,
                        pick,
                    );
                }
            }
        }
    }

    // Vertex markers stamp last so they paint over the stroke / mesh.
    // Positions are the data vertices, captured before `expand` and
    // corner rounding deformed the rings.
    if vm_active {
        for ((pts, src), vms) in stamp_pts.iter().zip(&rings_source).zip(&ring_vmarkers) {
            for (&(_, k), &at) in src.iter().zip(pts) {
                if let Some(m) = &vms[k] {
                    emit_vertex_marker(scene, at, m, xform, ctx.shapes, ctx.dpi, pick);
                }
            }
        }
    }
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use crate::color::Color;
    use crate::geometry::Rect;
    use crate::plot::geom::{DirectScaleResolver, Raw};
    use crate::plot::value::Value;
    use crate::scene::recording::{Op, RecordingScene};

    fn shapes() -> crate::shape::ShapeRegistry {
        crate::shape::ShapeRegistry::with_builtins()
    }

    fn ctx<'a>(
        panel: Rect,
        registry: &'a crate::shape::ShapeRegistry,
        scales: &'a DirectScaleResolver<'a>,
    ) -> GeomContext<'a> {
        GeomContext::new(panel, 96.0, registry, scales)
    }

    fn red() -> Color {
        Color::new([1.0, 0.0, 0.0, 1.0])
    }

    // ── build() ──

    #[test]
    fn no_keys_synthesises_single_mark() {
        let g = PolygonGeom::builder()
            .set("x", vec![0.0_f64, 1.0, 1.0, 0.0])
            .set("y", vec![0.0_f64, 0.0, 1.0, 1.0])
            .build();
        assert_eq!(g.len(), 4);
        assert_eq!(g.mark_count(), 1);
    }

    #[test]
    fn explicit_keys_define_marks() {
        let g = PolygonGeom::builder()
            .keys(vec!["A", "A", "A", "B", "B", "B"])
            .set("x", vec![0.0_f64, 1.0, 0.0, 2.0, 3.0, 2.0])
            .set("y", vec![0.0_f64, 0.0, 1.0, 0.0, 0.0, 1.0])
            .build();
        assert_eq!(g.mark_count(), 2);
    }

    #[test]
    fn ring_channel_buckets_within_mark() {
        // Single mark with two rings: outer (4 vertices, ring=0) +
        // inner hole (4 vertices, ring=1).
        let g = PolygonGeom::builder()
            .set("x", vec![0.0_f64, 1.0, 1.0, 0.0, 0.25, 0.75, 0.75, 0.25])
            .set("y", vec![0.0_f64, 0.0, 1.0, 1.0, 0.25, 0.25, 0.75, 0.75])
            .set("ring", vec![0_i32, 0, 0, 0, 1, 1, 1, 1])
            .build();
        let marks = g.build_marks();
        assert_eq!(marks.len(), 1);
        assert_eq!(marks[0].rings.len(), 2);
        assert_eq!(marks[0].rings[0], vec![0, 1, 2, 3]);
        assert_eq!(marks[0].rings[1], vec![4, 5, 6, 7]);
    }

    #[test]
    fn unset_ring_means_single_ring_per_mark() {
        let g = PolygonGeom::builder()
            .keys(vec!["A", "A", "A", "B", "B", "B"])
            .set("x", vec![0.0_f64, 1.0, 0.0, 2.0, 3.0, 2.0])
            .set("y", vec![0.0_f64, 0.0, 1.0, 0.0, 0.0, 1.0])
            .build();
        let marks = g.build_marks();
        assert_eq!(marks.len(), 2);
        for m in &marks {
            assert_eq!(
                m.rings.len(),
                1,
                "mark should have one ring when ring is unset"
            );
        }
    }

    #[test]
    #[should_panic(expected = "missing required channel")]
    fn missing_x_panics() {
        PolygonGeom::builder()
            .set("y", vec![0.0_f64, 1.0, 0.0])
            .build();
    }

    #[test]
    #[should_panic(expected = "does not match")]
    fn length_mismatch_panics() {
        PolygonGeom::builder()
            .set("x", vec![0.0_f64, 1.0, 0.0])
            .set("y", vec![0.0_f64, 1.0])
            .build();
    }

    // ── Drawing ──

    #[test]
    fn fills_one_subpath_when_one_ring() {
        let mut g = PolygonGeom::builder()
            .set("x", vec![0.1_f64, 0.5, 0.9, 0.5])
            .set("y", vec![0.5_f64, 0.1, 0.5, 0.9])
            .set("fill", red())
            .build();
        g.rebuild_diff_against_previous();
        let shapes = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        let fills = scene
            .ops
            .iter()
            .filter(|op| matches!(op, Op::Fill { .. }))
            .count();
        assert_eq!(fills, 1);
    }

    #[test]
    fn fills_with_even_odd_rule() {
        let mut g = PolygonGeom::builder()
            .set("x", vec![0.1_f64, 0.9, 0.9, 0.1])
            .set("y", vec![0.1_f64, 0.1, 0.9, 0.9])
            .set("fill", red())
            .build();
        g.rebuild_diff_against_previous();
        let shapes = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        let rule = scene
            .ops
            .iter()
            .find_map(|op| match op {
                Op::Fill { rule, .. } => Some(*rule),
                _ => None,
            })
            .expect("fill");
        assert!(matches!(rule, FillRule::EvenOdd));
    }

    #[test]
    fn polygon_with_hole_produces_two_closed_subpaths() {
        let mut g = PolygonGeom::builder()
            .set("x", vec![0.1_f64, 0.9, 0.9, 0.1, 0.35, 0.65, 0.65, 0.35])
            .set("y", vec![0.1_f64, 0.1, 0.9, 0.9, 0.35, 0.35, 0.65, 0.65])
            .set("ring", vec![0_i32, 0, 0, 0, 1, 1, 1, 1])
            .set("fill", red())
            .build();
        g.rebuild_diff_against_previous();
        let shapes = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        for op in &scene.ops {
            if let Op::Fill { path, .. } = op {
                // Two ClosePath elements = two sub-paths.
                let close_count = path
                    .elements()
                    .iter()
                    .filter(|el| matches!(el, crate::path::PathEl::ClosePath))
                    .count();
                assert_eq!(close_count, 2);
                let move_count = path
                    .elements()
                    .iter()
                    .filter(|el| matches!(el, crate::path::PathEl::MoveTo(_)))
                    .count();
                assert_eq!(move_count, 2);
                return;
            }
        }
        panic!("no fill op emitted");
    }

    #[test]
    fn nonfinite_vertex_skipped_within_ring() {
        // A square with one bad vertex — the remaining 3 close into a triangle.
        let mut g = PolygonGeom::builder()
            .set("x", vec![0.1_f64, f64::NAN, 0.9, 0.1])
            .set("y", vec![0.1_f64, 0.1, 0.9, 0.9])
            .set("fill", red())
            .build();
        g.rebuild_diff_against_previous();
        let shapes = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        let fills = scene
            .ops
            .iter()
            .filter(|op| matches!(op, Op::Fill { .. }))
            .count();
        assert_eq!(fills, 1);
    }

    #[test]
    fn radar_ring_closes_across_the_seam() {
        // Radar polygon over 5 categories, vertices at the band
        // centres. Every edge — the closing one included — joins two
        // adjacent spokes, so the ring is exactly its 5 vertices with
        // no densification. Retracing the perimeter on the closing
        // edge would add one point per spoke walked back over.
        let panel = Rect::new(0.0, 0.0, 400.0, 400.0);
        let proj = crate::plot::projection::Projection::radar(5);
        let mut g = PolygonGeom::builder()
            .set("x", Raw(vec![0.1_f64, 0.3, 0.5, 0.7, 0.9]))
            .set("y", Raw(vec![0.5_f64, 0.2, 0.4, 0.7, 0.6]))
            .set("fill", red())
            .build();
        g.rebuild_diff_against_previous();
        let shapes = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &GeomContext::with_projection(panel, 96.0, &shapes, &scales, &proj),
        );
        for op in &scene.ops {
            if let Op::Fill { path, .. } = op {
                let vertices = path
                    .elements()
                    .iter()
                    .filter(|el| {
                        matches!(
                            el,
                            crate::path::PathEl::MoveTo(_) | crate::path::PathEl::LineTo(_)
                        )
                    })
                    .count();
                assert_eq!(vertices, 5, "ring should hold only its own vertices");
                return;
            }
        }
        panic!("no fill op emitted");
    }

    #[test]
    fn ring_with_under_three_finite_vertices_dropped() {
        // Outer ring has 4 vertices; hole ring has only 2 (degenerate)
        // — hole should be silently dropped but outer renders.
        let mut g = PolygonGeom::builder()
            .set("x", vec![0.1_f64, 0.9, 0.9, 0.1, 0.4, 0.6])
            .set("y", vec![0.1_f64, 0.1, 0.9, 0.9, 0.5, 0.5])
            .set("ring", vec![0_i32, 0, 0, 0, 1, 1])
            .set("fill", red())
            .build();
        g.rebuild_diff_against_previous();
        let shapes = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        for op in &scene.ops {
            if let Op::Fill { path, .. } = op {
                let close_count = path
                    .elements()
                    .iter()
                    .filter(|el| matches!(el, crate::path::PathEl::ClosePath))
                    .count();
                assert_eq!(close_count, 1, "only outer ring should render");
                return;
            }
        }
        panic!("no fill op emitted");
    }

    #[test]
    fn no_fill_no_stroke_emits_nothing() {
        // Colour defaults cleared: the channel-or-nothing semantic.
        let mut theme = crate::plot::theme::Theme::default();
        theme.plot.geom.polygon.fill = None;
        theme.plot.geom.polygon.stroke = None;
        let mut g = PolygonGeom::builder()
            .set("x", vec![0.1_f64, 0.9, 0.5])
            .set("y", vec![0.1_f64, 0.1, 0.9])
            .build();
        g.rebuild_diff_against_previous();
        let shapes = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales).with_theme(&theme),
        );
        assert!(scene.ops.is_empty());
    }

    #[test]
    fn stroke_only_traces_outline() {
        // Fill default cleared so the stroke-only case is exercised.
        let mut theme = crate::plot::theme::Theme::default();
        theme.plot.geom.polygon.fill = None;
        let mut g = PolygonGeom::builder()
            .set("x", vec![0.1_f64, 0.9, 0.5])
            .set("y", vec![0.1_f64, 0.1, 0.9])
            .set("stroke", red())
            .set("linewidth", 2.0_f64)
            .build();
        g.rebuild_diff_against_previous();
        let shapes = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales).with_theme(&theme),
        );
        let (fills, strokes) = scene.ops.iter().fold((0, 0), |(f, s), op| match op {
            Op::Fill { .. } => (f + 1, s),
            Op::Stroke { .. } => (f, s + 1),
            _ => (f, s),
        });
        assert_eq!(fills, 0);
        assert_eq!(strokes, 1);
    }

    #[test]
    fn within_mark_fill_divergence_uses_first_row() {
        // Two-vertex polygon (degenerate to test channel resolution).
        // Use 3+ vertices so the ring isn't dropped.
        let red_solid = Color::new([1.0, 0.0, 0.0, 1.0]);
        let blue_solid = Color::new([0.0, 0.0, 1.0, 1.0]);
        let mut g = PolygonGeom::builder()
            .keys(vec!["A", "A", "A"])
            .set("x", vec![0.1_f64, 0.9, 0.5])
            .set("y", vec![0.1_f64, 0.1, 0.9])
            .set("fill", vec![red_solid, blue_solid, blue_solid])
            .build();
        g.rebuild_diff_against_previous();
        let shapes = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        for op in &scene.ops {
            if let Op::Fill {
                brush: crate::brush::Brush::Solid(c),
                ..
            } = op
            {
                // First-row fill: red.
                assert_eq!(*c, red_solid);
                return;
            }
        }
        panic!("no fill op emitted");
    }

    #[test]
    fn diff_marks_enter_on_first_draw() {
        let mut g = PolygonGeom::builder()
            .keys(vec!["A", "A", "A", "B", "B", "B"])
            .set("x", vec![0.0_f64, 1.0, 0.0, 2.0, 3.0, 2.0])
            .set("y", vec![0.0_f64, 0.0, 1.0, 0.0, 0.0, 1.0])
            .build();
        g.rebuild_diff_against_previous();
        assert_eq!(g.state.enter.len(), 2);
        assert_eq!(g.state.exit.len(), 0);
    }

    #[test]
    fn diff_mark_exits_when_removed() {
        let mut g = PolygonGeom::builder()
            .keys(vec!["A", "A", "A", "B", "B", "B"])
            .set("x", vec![0.0_f64, 1.0, 0.0, 2.0, 3.0, 2.0])
            .set("y", vec![0.0_f64, 0.0, 1.0, 0.0, 0.0, 1.0])
            .build();
        g.rebuild_diff_against_previous();
        g.update(|b| {
            b.keys(vec!["A", "A", "A"]);
            b.set("x", vec![0.0_f64, 1.0, 0.0]);
            b.set("y", vec![0.0_f64, 0.0, 1.0]);
        });
        g.rebuild_diff_against_previous();
        assert_eq!(g.state.exit.len(), 1);
        assert!(g.state.exit[0].key_eq(&Value::String(Arc::from("B"))));
    }

    #[test]
    fn pick_id_per_mark_resolves_from_first_row() {
        // Per-mark pick id: each mark gets the pick_id value from its
        // first row. Within-mark variation is silently ignored.
        let mut g = PolygonGeom::builder()
            .keys(vec!["A", "A", "A", "B", "B", "B", "C", "C", "C"])
            .set("x", vec![0.0_f64, 0.2, 0.1, 0.4, 0.6, 0.5, 0.7, 0.9, 0.8])
            .set("y", vec![0.0_f64, 0.0, 0.2, 0.0, 0.0, 0.2, 0.0, 0.0, 0.2])
            .set("fill", red())
            .set("pick_id", vec![1001_i64, 0, 0, 2002, 0, 0, 3003, 0, 0])
            .build();
        g.rebuild_diff_against_previous();
        let shapes = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        let picks: Vec<u32> = scene
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Fill {
                    pick_id: crate::pick::PickId::Id(n),
                    ..
                } => Some(*n),
                _ => None,
            })
            .collect();
        assert_eq!(picks, vec![1001, 2002, 3003]);
    }

    #[test]
    fn declared_channels_alphabetical() {
        let g = PolygonGeom::builder()
            .set("x", vec![0.0_f64, 1.0, 0.0])
            .set("y", vec![0.0_f64, 0.0, 1.0])
            .set("fill", red())
            .build();
        let names: Vec<&str> = g.declared_channels().iter().map(|d| d.name).collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted);
    }

    // ── corner_radius / expand ──

    fn fill_path(scene: &RecordingScene) -> Option<crate::path::Path> {
        scene.ops.iter().find_map(|op| match op {
            Op::Fill { path, .. } => Some(path.clone()),
            _ => None,
        })
    }

    #[test]
    fn corner_radius_produces_fillets_per_corner() {
        // Unit square (4 corners) drawn via Raw fractions, with
        // corner_radius set → 4 fillets in the resulting path.
        let mut g = PolygonGeom::builder()
            .set("x", Raw(vec![0.2_f64, 0.8, 0.8, 0.2]))
            .set("y", Raw(vec![0.2_f64, 0.2, 0.8, 0.8]))
            .set("fill", red())
            .set("corner_radius", 5.0_f64)
            .build();
        g.rebuild_diff_against_previous();
        let shapes = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        let path = fill_path(&scene).expect("fill");
        let curves = path
            .elements()
            .iter()
            .filter(|el| matches!(el, crate::path::PathEl::CurveTo(_, _, _)))
            .count();
        assert_eq!(curves, 4);
    }

    #[test]
    fn expand_grows_polygon_bbox() {
        // Square 60×60 at panel fractions 0.2..0.8 → 20..80 px on a
        // 100-px panel, so bbox is 60 wide. expand = 5pt (≈ 6.67px at
        // 96 dpi) grows each side outward → bbox 60 + 2*6.67 ≈ 73.33.
        use crate::geometry::Shape as _;
        let mut g = PolygonGeom::builder()
            .set("x", Raw(vec![0.2_f64, 0.8, 0.8, 0.2]))
            .set("y", Raw(vec![0.2_f64, 0.2, 0.8, 0.8]))
            .set("fill", red())
            .set("expand", 5.0_f64)
            .build();
        g.rebuild_diff_against_previous();
        let shapes = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        let path = fill_path(&scene).expect("fill");
        let bb = path.bounding_box();
        let expected_width = 60.0 + 2.0 * 5.0 * 96.0 / 72.0;
        assert!(
            (bb.width() - expected_width).abs() < 0.5,
            "width = {}, expected ~{}",
            bb.width(),
            expected_width
        );
    }

    #[test]
    fn expand_then_corner_radius_order_is_fixed() {
        // expand first → corner_radius applied to the expanded
        // outline. The test just verifies the combination doesn't
        // panic and the output has curves (from rounding) plus a
        // bbox at least as large as the un-expanded original.
        use crate::geometry::Shape as _;
        let mut g = PolygonGeom::builder()
            .set("x", Raw(vec![0.2_f64, 0.8, 0.8, 0.2]))
            .set("y", Raw(vec![0.2_f64, 0.2, 0.8, 0.8]))
            .set("fill", red())
            .set("expand", 5.0_f64)
            .set("corner_radius", 3.0_f64)
            .build();
        g.rebuild_diff_against_previous();
        let shapes = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        let path = fill_path(&scene).expect("fill");
        let curves = path
            .elements()
            .iter()
            .filter(|el| matches!(el, crate::path::PathEl::CurveTo(_, _, _)))
            .count();
        assert!(
            curves >= 4,
            "expected ≥ 4 curves after expand+round, got {curves}"
        );
        let bb = path.bounding_box();
        // Outer bbox should at least cover the expanded edges.
        assert!(bb.width() > 65.0, "width = {}", bb.width());
    }

    #[test]
    fn linetype_marker_stamps_around_closed_perimeter() {
        // Polygon with a marker-only linetype. Closed-shape semantics:
        // - markers are stamped along the perimeter via fill ops;
        // - marker fill colour is the stroke colour (does NOT consult
        //   the `"fill"` channel — that fills the polygon interior);
        // - gaps are distributed so the pattern wraps seamlessly,
        //   meaning we get an integer number of markers around the
        //   loop with no visible seam.
        use crate::plot::geom::linetype;
        let pat = linetype::pattern([linetype::marker("circle"), linetype::gap(5.0)]);
        let blue = Color::new([0.0, 0.0, 1.0, 1.0]);
        let mut g = PolygonGeom::builder()
            // Unit square in Raw [0, 1] fractions; on a 100×100 panel
            // this paints a 100×100 square (perimeter = 400 px).
            .set("x", Raw(vec![0.0_f64, 1.0, 1.0, 0.0]))
            .set("y", Raw(vec![0.0_f64, 0.0, 1.0, 1.0]))
            .set("stroke", red())
            // Polygon interior fill — markers ignore this and use the
            // stroke colour.
            .set("fill", blue)
            .set("linewidth", 4.0_f64)
            .set("linetype", Value::Linetype(pat))
            .build();
        g.rebuild_diff_against_previous();
        let shapes = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        // Marker-only pattern emits no dash sub-strokes.
        let strokes = scene
            .ops
            .iter()
            .filter(|op| matches!(op, Op::Stroke { .. }))
            .count();
        assert_eq!(strokes, 0, "marker-only pattern emits no Dash strokes");

        // Fills: 1 polygon-interior fill + N marker stamps. The first
        // fill is the polygon interior in `blue`; the rest are
        // markers in the stroke colour.
        let fill_colors: Vec<crate::color::Color> = scene
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Fill {
                    brush: crate::brush::Brush::Solid(c),
                    ..
                } => Some(*c),
                _ => None,
            })
            .collect();
        assert!(fill_colors.len() >= 2, "expected interior + markers");
        assert_eq!(fill_colors[0], blue, "first fill = polygon interior");
        for c in &fill_colors[1..] {
            assert_eq!(
                *c,
                red(),
                "marker fill defaults to stroke colour on closed shapes"
            );
        }

        // Distributed walk: period = (1 + 5) units × linewidth_px =
        // 32 px; perimeter = 400 px → round(400/32) = 13 markers.
        assert_eq!(
            fill_colors.len() - 1,
            13,
            "got {} markers around perimeter",
            fill_colors.len() - 1
        );
    }

    // ─── Phase E.5: ribbon-mode outline tests ─────────────────────────────

    fn stroke_count(scene: &RecordingScene) -> usize {
        scene
            .ops
            .iter()
            .filter(|op| matches!(op, Op::Stroke { .. }))
            .count()
    }

    fn mesh_count(scene: &RecordingScene) -> usize {
        scene
            .ops
            .iter()
            .filter(|op| matches!(op, Op::DrawMesh { .. }))
            .count()
    }

    #[test]
    fn polygon_constant_outline_stays_on_stroke_path() {
        let mut g = PolygonGeom::builder()
            .set("x", Raw(vec![0.0_f64, 1.0, 1.0, 0.0]))
            .set("y", Raw(vec![0.0_f64, 0.0, 1.0, 1.0]))
            .set("fill", red())
            .set("stroke", red())
            .set("linewidth", 2.0_f64)
            .build();
        g.rebuild_diff_against_previous();
        let r = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &r, &scales),
        );
        // One fill (interior) + one stroke (outline) → no mesh.
        assert_eq!(mesh_count(&scene), 0);
        assert_eq!(stroke_count(&scene), 1);
    }

    #[test]
    fn polygon_varying_linewidth_upgrades_outline_to_mesh() {
        let mut g = PolygonGeom::builder()
            .set("x", Raw(vec![0.0_f64, 1.0, 1.0, 0.0]))
            .set("y", Raw(vec![0.0_f64, 0.0, 1.0, 1.0]))
            .set("fill", red())
            .set("stroke", red())
            .set("linewidth", vec![2.0_f64, 6.0, 2.0, 6.0])
            .build();
        g.rebuild_diff_against_previous();
        let r = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &r, &scales),
        );
        // Fill stays as Op::Fill; outline upgraded to mesh.
        assert_eq!(stroke_count(&scene), 0);
        assert_eq!(mesh_count(&scene), 1);
    }

    #[test]
    fn polygon_varying_stroke_color_upgrades_outline() {
        let red_c = Color::new([1.0, 0.0, 0.0, 1.0]);
        let blue_c = Color::new([0.0, 0.0, 1.0, 1.0]);
        let mut g = PolygonGeom::builder()
            .set("x", Raw(vec![0.0_f64, 1.0, 1.0, 0.0]))
            .set("y", Raw(vec![0.0_f64, 0.0, 1.0, 1.0]))
            .set("fill", red_c)
            .set("stroke", vec![red_c, blue_c, red_c, blue_c])
            .set("linewidth", 2.0_f64)
            .build();
        g.rebuild_diff_against_previous();
        let r = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &r, &scales),
        );
        assert_eq!(stroke_count(&scene), 0);
        assert_eq!(mesh_count(&scene), 1);
    }

    #[test]
    fn polygon_zero_linewidth_at_first_row_still_renders_outline() {
        // A `linewidth` range starting at 0 puts a zero on the mark's
        // first row. The per-ring widths carry the rest, so the outline
        // renders with a pinch at that vertex rather than vanishing.
        let mut g = PolygonGeom::builder()
            .set("x", Raw(vec![0.0_f64, 1.0, 1.0, 0.0]))
            .set("y", Raw(vec![0.0_f64, 0.0, 1.0, 1.0]))
            .set("fill", red())
            .set("stroke", red())
            .set("linewidth", vec![0.0_f64, 10.0, 20.0, 30.0])
            .build();
        g.rebuild_diff_against_previous();
        let r = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &r, &scales),
        );
        assert_eq!(stroke_count(&scene), 0);
        assert_eq!(mesh_count(&scene), 1);
    }

    #[test]
    fn polygon_expand_blocks_ribbon_upgrade() {
        let mut g = PolygonGeom::builder()
            .set("x", Raw(vec![0.0_f64, 1.0, 1.0, 0.0]))
            .set("y", Raw(vec![0.0_f64, 0.0, 1.0, 1.0]))
            .set("fill", red())
            .set("stroke", red())
            .set("linewidth", vec![2.0_f64, 6.0, 2.0, 6.0])
            .set("expand", 2.0_f64)
            .build();
        g.rebuild_diff_against_previous();
        let r = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &r, &scales),
        );
        assert_eq!(stroke_count(&scene), 1);
        assert_eq!(mesh_count(&scene), 0);
    }

    #[test]
    fn polygon_dashed_linetype_upgrades_outline_to_per_dash_meshes() {
        // A non-solid linetype with varying linewidth: the pattern is
        // walked around the ring, one ribbon mesh per dash, no uniform
        // stroke.
        let mut g = PolygonGeom::builder()
            .set("x", Raw(vec![0.0_f64, 1.0, 1.0, 0.0]))
            .set("y", Raw(vec![0.0_f64, 0.0, 1.0, 1.0]))
            .set("fill", red())
            .set("stroke", red())
            .set("linewidth", vec![2.0_f64, 6.0, 2.0, 6.0])
            .set(
                "linetype",
                Value::Linetype(crate::plot::geom::linetype::dashed()),
            )
            .build();
        g.rebuild_diff_against_previous();
        let r = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &r, &scales),
        );
        assert_eq!(stroke_count(&scene), 0);
        assert!(
            mesh_count(&scene) >= 2,
            "several dashes around the ring, got {}",
            mesh_count(&scene)
        );
    }

    #[test]
    fn polygon_dashed_walk_starts_at_the_thinnest_vertex() {
        // The seam is least visible where the ring is thinnest, so the
        // walk begins there: the first dash hugs the edge leaving the
        // thinnest corner. Square vertices in data order: (0,0) bl,
        // (1,0) br, (1,1) tr, (0,1) tl; the thinnest is vertex 0 at
        // panel px (0, 100), and the first dash runs along the bottom
        // edge (y = 100) from it.
        let mut g = PolygonGeom::builder()
            .set("x", Raw(vec![0.0_f64, 1.0, 1.0, 0.0]))
            .set("y", Raw(vec![0.0_f64, 0.0, 1.0, 1.0]))
            .set("fill", red())
            .set("stroke", red())
            .set("linewidth", vec![1.0_f64, 4.0, 8.0, 12.0])
            .set(
                "linetype",
                Value::Linetype(crate::plot::geom::linetype::dashed()),
            )
            .build();
        g.rebuild_diff_against_previous();
        let r = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &r, &scales),
        );
        let first = scene
            .ops
            .iter()
            .find_map(|op| match op {
                Op::DrawMesh { mesh, .. } => Some(mesh),
                _ => None,
            })
            .expect("a dash mesh");
        let cx = first.vertices.iter().map(|v| v.x).sum::<f64>() / first.vertices.len() as f64;
        let cy = first.vertices.iter().map(|v| v.y).sum::<f64>() / first.vertices.len() as f64;
        assert!(
            cx < 50.0 && cy > 50.0,
            "first dash leaves the thinnest corner along the bottom edge: ({cx}, {cy})"
        );
    }

    #[test]
    fn polygon_dashed_marker_pattern_stamps_at_local_width() {
        // A marker-bearing pattern on a ramping width: stamps size
        // themselves from the ring's local width, so they grow along
        // the walk.
        use crate::plot::geom::linetype;
        let pat = linetype::pattern([linetype::marker("circle"), linetype::gap(6.0)]);
        let mut g = PolygonGeom::builder()
            .set("x", Raw(vec![0.0_f64, 1.0, 1.0, 0.0]))
            .set("y", Raw(vec![0.0_f64, 0.0, 1.0, 1.0]))
            .set("fill", red())
            .set("stroke", red())
            .set("linewidth", vec![1.0_f64, 4.0, 8.0, 12.0])
            .set("linetype", Value::Linetype(pat))
            .build();
        g.rebuild_diff_against_previous();
        let r = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &r, &scales),
        );
        // First fill is the interior; the rest are marker stamps.
        let stamp_scales: Vec<f64> = scene
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Fill { transform, .. } => Some(transform.determinant().abs().sqrt()),
                _ => None,
            })
            .skip(1)
            .collect();
        assert!(
            stamp_scales.len() >= 2,
            "several marker stamps, got {stamp_scales:?}"
        );
        let min = stamp_scales.iter().cloned().fold(f64::INFINITY, f64::min);
        let max = stamp_scales
            .iter()
            .cloned()
            .fold(f64::NEG_INFINITY, f64::max);
        assert!(
            max > min * 1.5,
            "stamp scale follows the ring's width ramp: min {min}, max {max}"
        );
    }

    #[test]
    fn polygon_ribbon_does_not_affect_fill() {
        let mut g = PolygonGeom::builder()
            .set("x", Raw(vec![0.0_f64, 1.0, 1.0, 0.0]))
            .set("y", Raw(vec![0.0_f64, 0.0, 1.0, 1.0]))
            .set("fill", red())
            .set("stroke", red())
            .set("linewidth", vec![2.0_f64, 6.0, 2.0, 6.0])
            .build();
        g.rebuild_diff_against_previous();
        let r = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &r, &scales),
        );
        // Exactly one fill op (the interior).
        let fills = scene
            .ops
            .iter()
            .filter(|op| matches!(op, Op::Fill { .. }))
            .count();
        assert_eq!(fills, 1);
    }

    // ── Vertex markers ──

    fn body_stroke_count(scene: &RecordingScene) -> usize {
        // Marker-outline strokes are scaled transforms; the ring
        // stroke(s) go out under the identity when no angle is set.
        scene
            .ops
            .iter()
            .filter(
                |op| matches!(op, Op::Stroke { transform, .. } if *transform == Affine::IDENTITY),
            )
            .count()
    }

    #[test]
    fn vertex_marker_stamps_at_ring_vertices() {
        // Fill default cleared so the count is marker stamps only.
        let mut theme = crate::plot::theme::Theme::default();
        theme.plot.geom.polygon.fill = None;
        let mut g = PolygonGeom::builder()
            .set("x", vec![0.0_f64, 1.0, 1.0, 0.0])
            .set("y", vec![0.0_f64, 0.0, 1.0, 1.0])
            .set("stroke", red())
            .set("vertex_marker", "circle")
            .build();
        g.rebuild_diff_against_previous();
        let r = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &r, &scales).with_theme(&theme),
        );
        let fills = scene
            .ops
            .iter()
            .filter(|op| matches!(op, Op::Fill { .. }))
            .count();
        assert_eq!(fills, 4, "one stamp per ring vertex");
    }

    #[test]
    fn vertex_marker_buffer_trims_stroke_ring_not_fill() {
        // A single buffered vertex (marker on vertex 0 only) splits
        // the stroke ring into one open sub-run; the interior fill
        // still emits from the untrimmed ring.
        let mut g = PolygonGeom::builder()
            .set("x", vec![0.0_f64, 1.0, 1.0, 0.0])
            .set("y", vec![0.0_f64, 0.0, 1.0, 1.0])
            .set("fill", red())
            .set("stroke", red())
            .set("vertex_marker", vec!["circle", "", "", ""])
            .set("vertex_marker_buffer", 9.0_f64)
            .build();
        g.rebuild_diff_against_previous();
        let r = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &r, &scales),
        );
        let fills = scene
            .ops
            .iter()
            .filter(|op| matches!(op, Op::Fill { .. }))
            .count();
        assert_eq!(fills, 2, "interior fill + 1 stamp");
        assert_eq!(
            body_stroke_count(&scene),
            1,
            "one open sub-run survives the single cut"
        );
    }

    #[test]
    fn vertex_marker_two_buffers_give_two_open_sub_runs() {
        // Cuts at opposite corners: two surviving sub-runs, and no
        // synthetic ring closure across either buffer gap.
        let mut g = PolygonGeom::builder()
            .set("x", vec![0.0_f64, 1.0, 1.0, 0.0])
            .set("y", vec![0.0_f64, 0.0, 1.0, 1.0])
            .set("stroke", red())
            .set("vertex_marker", vec!["circle", "", "circle", ""])
            .set("vertex_marker_buffer", 9.0_f64)
            .build();
        g.rebuild_diff_against_previous();
        let r = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &r, &scales),
        );
        assert_eq!(body_stroke_count(&scene), 2);
    }

    #[test]
    fn vertex_marker_specs_stay_aligned_when_a_ring_drops_out() {
        // Three rings; the middle one is entirely NaN and drops out of
        // the projected rings. The last ring's stamps must resolve
        // against its own rows — not the dropped ring's, which name no
        // marker at all. Fill default cleared so the count is marker
        // stamps only.
        let mut theme = crate::plot::theme::Theme::default();
        theme.plot.geom.polygon.fill = None;
        let mut g = PolygonGeom::builder()
            .set(
                "x",
                vec![
                    0.0_f64,
                    1.0,
                    1.0,
                    0.0, //
                    f64::NAN,
                    f64::NAN,
                    f64::NAN,
                    f64::NAN, //
                    2.0,
                    3.0,
                    3.0,
                    2.0,
                ],
            )
            .set(
                "y",
                vec![
                    0.0_f64,
                    0.0,
                    1.0,
                    1.0, //
                    f64::NAN,
                    f64::NAN,
                    f64::NAN,
                    f64::NAN, //
                    0.0,
                    0.0,
                    1.0,
                    1.0,
                ],
            )
            .set("ring", vec![0_i32, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2])
            .set("stroke", red())
            .set(
                "vertex_marker",
                vec![
                    "circle", "circle", "circle", "circle", //
                    "", "", "", "", //
                    "circle", "circle", "circle", "circle",
                ],
            )
            .build();
        g.rebuild_diff_against_previous();
        let r = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &r, &scales).with_theme(&theme),
        );
        let fills = scene
            .ops
            .iter()
            .filter(|op| matches!(op, Op::Fill { .. }))
            .count();
        assert_eq!(fills, 8, "both surviving rings stamp at all four vertices");
    }
}
