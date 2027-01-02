//! `LineGeom` — vectorised polylines drawn at scaled `(x, y)` positions.
//!
//! The model for **multi-row-per-mark geoms**. The `Keys` column carries
//! mark identity: rows sharing a key value belong to the same line.
//! Unique key values, in first-appearance order, define the marks.
//! Within a mark, rows are connected in source order; the geom does not
//! sort. A vertex whose `x` or `y` doesn't resolve to a finite position
//! breaks the line: the run in progress ends and the next one starts
//! after the gap.
//!
//! Channels consumed:
//!
//! - `"x"` — vertex x (required; data; numeric).
//! - `"y"` — vertex y (required; data; numeric).
//! - `"z"` — vertex z (optional; data; numeric). Read only by
//!   projections that consume a third spatial channel (Ternary, as its
//!   third barycentric weight); ignored elsewhere.
//! - `"x_offset"` / `"y_offset"` — absolute pt offset added per vertex.
//! - `"x_band"` / `"y_band"` — band-fraction offset folded into the
//!   scale's `map_with_offset` (per vertex).
//! - `"stroke"` — outline color (per-mark; first-row-of-mark). Also
//!   used as the stroke color for any markers in the linetype.
//! - `"stroke_opacity"` — overrides alpha of `"stroke"` (per-mark).
//! - `"fill"` — fill color for markers in the linetype (per-mark;
//!   defaults to the resolved stroke color when unset). The line
//!   itself is stroked, not filled — this channel only affects marker
//!   interiors.
//! - `"linewidth"` — stroke width in pt (per-mark; default 1.0 pt).
//!   Also dictates the marker size (markers are sized to one
//!   `linewidth` of arc length, rotated to the local tangent).
//! - `"linetype"` — [`LinetypeStep`](crate::LinetypeStep) pattern (per-mark; default
//!   solid). Even-length, alternating Dash | Marker and Gap. A pure
//!   dashed pattern (no Marker entries) renders via the kurbo stroke
//!   fast path; patterns containing Marker entries walk the polyline
//!   in arc length and emit per-step strokes + shape stamps. Use the
//!   [`crate::plot::geom::linetype`] helpers (`dash` / `gap` /
//!   `marker` / `pattern` / canonical patterns).
//! - `"dash_offset"` — phase shift along the dash pattern in pt
//!   (per-mark). Has no effect on solid lines.
//! - `"cap"` — line cap style: `"butt"` / `"round"` / `"square"`
//!   (per-mark; default `"butt"`).
//! - `"join"` — line join style: `"miter"` / `"round"` / `"bevel"`
//!   (per-mark; default `"miter"`).
//! - `"corner_radius"` — fillet size in pt at each vertex of the
//!   polyline (per-mark; default `0.0` — sharp corners). Maps to
//!   [`CornerRounding::max_cut`](crate::primitives::CornerRounding); the
//!   actual fillet is clamped to half the shorter adjacent segment.
//! - `"clip_start_radius"` / `"clip_end_radius"` — circle clip radius
//!   in pt at the polyline's first / last vertex (per-mark; default
//!   `0.0` — no clip). When non-zero, the polyline is trimmed where it
//!   exits a circle of that radius centred on the first / last vertex.
//!   Use for arrowhead attachment or for trimming edges to node
//!   boundaries in graph layouts.
//! - `"start_marker"` / `"end_marker"` — shape name stamped at the
//!   polyline's first / last vertex (per-mark; default none).
//! - `"start_marker_size"` / `"end_marker_size"` — marker size in pt
//!   (per-mark; default 3 × the resolved linewidth). A relative value
//!   (`rel(f)`) multiplies the resolved linewidth, e.g. `rel(4.0)` —
//!   including when linewidth is data-mapped.
//! - `"start_marker_fill"` / `"end_marker_fill"` — marker interior
//!   colour (per-mark; defaults to the resolved stroke colour).
//! - `"start_marker_invert"` / `"end_marker_invert"` — flip the
//!   marker to point inward (per-mark; default `false`).
//! - `"vertex_marker"` — shape name stamped **upright** at every
//!   vertex of the polyline (per-vertex; default none). Unlike the
//!   endpoint-marker channels this resolves at each row of the mark,
//!   so it can be data-mapped. Vertices whose position doesn't
//!   resolve (gap breaks) get no stamp; gap-adjacent run terminals
//!   do. Stamps sit at the data vertices: `"corner_radius"` pulls the
//!   stroke off a vertex but never moves a stamp.
//! - `"vertex_marker_size"` — marker size in pt (per-vertex; default
//!   3 × the vertex's resolved linewidth). A relative value
//!   (`rel(f)`) multiplies the resolved linewidth.
//! - `"vertex_marker_fill"` / `"vertex_marker_stroke"` — marker
//!   interior / outline colour (per-vertex; both default to the
//!   vertex's resolved stroke colour). A fully transparent fill
//!   leaves an open (hollow) marker; a fully transparent stroke
//!   drops the outline ring.
//! - `"vertex_marker_buffer"` — clearance in pt beyond the marker's
//!   own extent (per-vertex; default `0.0`). The stroke is trimmed
//!   buffer + extent of arc length on both sides of the vertex so
//!   the marker sits in a clean gap — the additive rule
//!   `clip_start_radius` follows for endpoint markers. Trims apply
//!   before corner rounding, each surviving sub-run restarts the
//!   dash phase, and the stroke is all they affect. A terminal that
//!   also carries `clip_start_radius` or an endpoint marker is
//!   trimmed twice: the endpoint clip is measured from the end the
//!   vertex trim left behind.
//! - `"angle"` — rotation in **radians** around the mark's centroid
//!   (mean of finite vertex positions in panel space), mathematical
//!   CCW. Per-mark; default `0.0`. Applies after vertex resolution
//!   (clip + corner rounding happen in the unrotated frame; the final
//!   constructed line is rotated as a rigid body around its centroid).
//!
//! Per-mark channels resolve once per line: the geom takes the value at
//! the *first row of the mark* (first row in source order whose key
//! equals the mark's key value) and uses it for the whole line. If the
//! channel's column varies within a mark, the divergence is silently
//! ignored — no averaging.
//!
//! Picking: per-mark via the `"pick_id"` channel. Resolved from the
//! mark's first row like every other per-mark channel — so a column
//! whose values are constant within a mark gives one pick id per
//! line; variation within a mark is silently ignored. Unset channel
//! → marks are non-pickable.

use crate::geometry::{Affine, Point};
use crate::plot::scale::Scale;
use crate::plot::value::{DataColumn, Value};
use crate::primitives::CornerRounding;
use crate::scene::SceneBuilder;
#[cfg(test)]
use crate::stroke::{Cap, Join};

use super::linetype;
use super::marks::{build_marks_from_column, MarkSlot};
use super::outline::{
    draw_curve_outline, draw_dashed_ribbon_curve, draw_ribbon_mode_curve, resolve_outline_spec,
    OutlineChannels, OutlineScales,
};
use super::project::{project_and_densify, PathOptions, PathVertex, VertexAttrs};
use super::resolve::{
    channel_color_space, channel_varies_across, emit_vertex_marker, offset_px, override_alpha,
    pt_to_px, resolve_angle_channel, resolve_color_channel, resolve_number_channel,
    resolve_number_channel_or, resolve_pick_id, resolve_vertex_marker, ChannelBind, PositionMap,
    VertexMarkerChannels, VertexMarkerScales,
};
use super::state::{finalize_state, require_x_and_siblings, GeomState, KeysStrategy};
use super::{BuildableGeom, Channel, ExpectedOutput, Geom, GeomBuilder, GeomContext, Keys};

// ─── Defaults ────────────────────────────────────────────────────────────────
// Style defaults (linewidth, cap, join) live on `theme.plot.geom.line` and
// are read at draw time via `ctx.theme.plot.geom.line.*`.

/// Catalog of channels this geom recognises, with their expected scale
/// output type.
const CHANNELS: &[(&str, ExpectedOutput)] = &[
    ("x", ExpectedOutput::Numbers),
    ("y", ExpectedOutput::Numbers),
    ("z", ExpectedOutput::Numbers),
    ("x_offset", ExpectedOutput::Numbers),
    ("y_offset", ExpectedOutput::Numbers),
    ("x_band", ExpectedOutput::Numbers),
    ("y_band", ExpectedOutput::Numbers),
    ("fill", ExpectedOutput::Colors),
    ("stroke", ExpectedOutput::Colors),
    ("stroke_opacity", ExpectedOutput::Numbers),
    ("linewidth", ExpectedOutput::Numbers),
    ("linetype", ExpectedOutput::Linetypes),
    ("dash_offset", ExpectedOutput::Numbers),
    ("cap", ExpectedOutput::Strings),
    ("join", ExpectedOutput::Strings),
    ("corner_radius", ExpectedOutput::Numbers),
    ("corner_max_angle", ExpectedOutput::Numbers),
    ("clip_start_radius", ExpectedOutput::Numbers),
    ("clip_end_radius", ExpectedOutput::Numbers),
    ("angle", ExpectedOutput::Numbers),
    ("pick_id", ExpectedOutput::Numbers),
    ("start_marker", ExpectedOutput::Strings),
    ("end_marker", ExpectedOutput::Strings),
    ("start_marker_size", ExpectedOutput::Numbers),
    ("end_marker_size", ExpectedOutput::Numbers),
    ("start_marker_fill", ExpectedOutput::Colors),
    ("end_marker_fill", ExpectedOutput::Colors),
    ("start_marker_invert", ExpectedOutput::Any),
    ("end_marker_invert", ExpectedOutput::Any),
    ("vertex_marker", ExpectedOutput::Strings),
    ("vertex_marker_size", ExpectedOutput::Numbers),
    ("vertex_marker_fill", ExpectedOutput::Colors),
    ("vertex_marker_stroke", ExpectedOutput::Colors),
    ("vertex_marker_buffer", ExpectedOutput::Numbers),
];

// ─── LineGeom ────────────────────────────────────────────────────────────────

/// A vectorised line geom. Non-generic; all channel data flows through
/// [`DataColumn`].
///
/// A row whose `x` or `y` is missing breaks the line it belongs to: the
/// vertices before it and the vertices after it are stroked as separate
/// polylines with a gap between them.
pub struct LineGeom {
    pub(crate) state: GeomState,
    /// Cached mark layout — rebuilt at the start of each `draw` /
    /// `rebuild_diff_against_previous`. One entry per unique key value
    /// in first-appearance order.
    pub(crate) marks: Vec<MarkSlot>,
}

crate::impl_geom_inherents_grouped!(LineGeom);

impl LineGeom {
    /// Build the mark layout from the current keys column.
    pub(crate) fn build_marks(&self) -> Vec<MarkSlot> {
        super::marks::build_marks(&self.state.keys)
    }
}

// ─── BuildableGeom impl ──────────────────────────────────────────────────────

impl BuildableGeom for LineGeom {
    fn build_from(builder: GeomBuilder<Self>) -> Self {
        let (keys_opt, channels) = builder.into_parts();
        let n = require_x_and_siblings(&channels, &["y"], "LineGeom");

        // Validate any user-supplied or constant linetype value to have
        // even length. Structural error caught at build time rather than
        // silently producing garbled dashes at draw.
        if let Some(ch) = channels.get("linetype") {
            validate_linetype_channel(ch);
        }

        let state = finalize_state(
            keys_opt,
            channels,
            n,
            KeysStrategy::OneMark,
            CHANNELS,
            "LineGeom",
        );
        LineGeom {
            state,
            marks: Vec::new(),
        }
    }
}

fn validate_linetype_channel(ch: &Channel) {
    match ch {
        Channel::Constant(Value::Linetype(p)) | Channel::RawConstant(Value::Linetype(p)) => {
            linetype::validate_pattern(p);
        }
        Channel::Constant(_) | Channel::RawConstant(_) => {} // non-Linetype constant — resolved at draw time
        Channel::Data(DataColumn::Linetype(v)) | Channel::RawData(DataColumn::Linetype(v)) => {
            for p in v.iter() {
                linetype::validate_pattern(p);
            }
        }
        Channel::Data(_) | Channel::RawData(_) => {} // non-Linetype column — resolved at draw time
    }
}

// ─── Draw-time channel/scale bundle ──────────────────────────────────────────

/// Channel + scale references for one `LineGeom::draw` call. Built once
/// at the top of `draw`, then threaded into [`draw_one_mark`]. `x_col`
/// and `y_col` are required; the per-mark styling fields are optional
/// (resolved against theme defaults when unbound).
#[derive(Clone, Copy)]
struct LineDrawCtx<'a> {
    x_col: &'a DataColumn,
    y_col: &'a DataColumn,
    x_scale: Option<&'a Scale>,
    y_scale: Option<&'a Scale>,
    /// Third spatial channel, read only by projections whose arity
    /// reaches it (Ternary); `None` when the geom carries no `"z"`.
    z_col: Option<&'a DataColumn>,
    z_scale: Option<&'a Scale>,
    /// Marker interior colour override, handed to
    /// [`resolve_outline_spec`] as the outline's marker fill.
    fill: ChannelBind<'a>,
    stroke: ChannelBind<'a>,
    stroke_opacity: ChannelBind<'a>,
    linewidth: ChannelBind<'a>,
    pick_id: ChannelBind<'a>,
    corner_radius: ChannelBind<'a>,
    corner_max_angle: ChannelBind<'a>,
    angle: ChannelBind<'a>,
    x_offset: ChannelBind<'a>,
    y_offset: ChannelBind<'a>,
    x_band: ChannelBind<'a>,
    y_band: ChannelBind<'a>,
    /// The stroke / linetype / cap / clip / endpoint-marker surface,
    /// resolved as one outline spec per mark.
    outline_ch: OutlineChannels<'a>,
    outline_sc: OutlineScales<'a>,
    /// The per-vertex marker surface, resolved per source row.
    vmarker_ch: VertexMarkerChannels<'a>,
    vmarker_sc: VertexMarkerScales<'a>,
}

impl<'a> LineDrawCtx<'a> {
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
            fill: b("fill"),
            stroke: b("stroke"),
            stroke_opacity: b("stroke_opacity"),
            linewidth: b("linewidth"),
            pick_id: b("pick_id"),
            corner_radius: b("corner_radius"),
            corner_max_angle: b("corner_max_angle"),
            angle: b("angle"),
            x_offset: b("x_offset"),
            y_offset: b("y_offset"),
            x_band: b("x_band"),
            y_band: b("y_band"),
            outline_ch: OutlineChannels::from_map(channels, ""),
            outline_sc: OutlineScales::from_ctx(ctx, ""),
            vmarker_ch: VertexMarkerChannels::from_map(channels),
            vmarker_sc: VertexMarkerScales::from_ctx(ctx),
        })
    }
}

// ─── Geom impl ───────────────────────────────────────────────────────────────

impl Geom for LineGeom {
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
        Some("line")
    }

    /// Override: number of unique key values, not row count.
    fn mark_count(&self) -> usize {
        if self.marks.is_empty() && !self.is_empty() {
            return self.build_marks().len();
        }
        self.marks.len()
    }

    /// Override: drop the cached mark layout when state rotates. The
    /// next `draw` / `rebuild_diff_against_previous` rebuilds it from
    /// the current keys column.
    fn invalidate_caches(&mut self) {
        self.marks.clear();
    }

    /// Override: rebuild diff at mark granularity (against derived
    /// unique-key columns) and refresh the cached mark layout.
    fn rebuild_diff_against_previous(&mut self) {
        if !self.state.dirty {
            return;
        }
        let next_marks = self.build_marks();
        let prev_marks = match &self.state.prev_keys {
            Keys::Explicit(col) if !col.is_empty() => build_marks_from_column(col),
            _ => Vec::new(),
        };
        let first_rows =
            |ms: &[MarkSlot]| -> Vec<usize> { ms.iter().map(|m| m.first_row).collect() };
        self.state.rebuild_grouped_diff(
            &first_rows(&prev_marks),
            &first_rows(&next_marks),
            "LineGeom",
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

        // If no marks have been cached yet (geom built but never drew /
        // had its diff rebuilt), build them on the fly. Cheap and keeps
        // `draw` callable without the orchestrator's dirty plumbing.
        let owned_marks;
        let marks: &[MarkSlot] = if self.marks.is_empty() && !self.is_empty() {
            owned_marks = self.build_marks();
            &owned_marks
        } else {
            &self.marks
        };
        if marks.is_empty() {
            return;
        }

        let dc = match LineDrawCtx::build(&self.state.channels, ctx) {
            Some(dc) => dc,
            None => return,
        };

        for mark in marks.iter() {
            draw_one_mark(scene, ctx, dc, mark);
        }
    }
}

/// Render a single line mark — channel resolution, polyline assembly,
/// projection densification, clip + corner rounding, stroke + marker
/// emission. Each mark is independent; the caller iterates.
fn draw_one_mark(
    scene: &mut dyn SceneBuilder,
    ctx: &GeomContext<'_>,
    dc: LineDrawCtx<'_>,
    mark: &MarkSlot,
) {
    let LineDrawCtx {
        x_col,
        y_col,
        x_scale,
        y_scale,
        fill,
        stroke: ChannelBind {
            ch: stroke_ch,
            scale: stroke_scale,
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
        pick_id:
            ChannelBind {
                ch: pick_id_ch,
                scale: pick_id_scale,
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
        outline_ch,
        outline_sc,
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

    // ── Per-mark channel resolution (first row of mark). ──
    //
    // The whole stroke / linetype / cap / endpoint-clip /
    // endpoint-marker surface resolves in one go; `xform` and
    // `corner_rounding` land on the spec further down, once the
    // vertices they depend on exist.
    let i0 = mark.first_row;
    let pick = resolve_pick_id(pick_id_ch, pick_id_scale, i0);
    let Some(mut spec) = resolve_outline_spec(
        ctx,
        (&ctx.theme.plot.geom.line).into(),
        &outline_ch,
        &outline_sc,
        fill,
        i0,
        pick,
    ) else {
        return; // no stroke → no line to draw
    };
    let stroke_color = spec.stroke_color;
    let linewidth_px = pt_to_px(spec.linewidth_pt, ctx.dpi);
    let corner_radius_pt =
        resolve_number_channel_or(corner_radius_ch, corner_radius_scale, i0, 0.0);

    // ── Ribbon-mode decision. Upgrade to a per-vertex
    // tessellated mesh when linewidth or stroke varies within
    // the mark. Gated to no corner rounding (curved beziers don't
    // compose with the polyline-only ribbon primitive); a non-solid
    // linetype is walked dash-by-dash, each dash its own mesh.
    let linewidth_varies = channel_varies_across(linewidth_ch, linewidth_scale, &mark.rows);
    let stroke_varies = channel_varies_across(stroke_ch, stroke_scale, &mark.rows)
        || channel_varies_across(stroke_opacity_ch, stroke_opacity_scale, &mark.rows);
    let ribbon_mode = corner_radius_pt == 0.0 && (linewidth_varies || stroke_varies);
    let stroke_space = channel_color_space(stroke_scale);

    // A non-positive width means "nothing to stroke" only when a
    // single width governs the whole mark. In ribbon mode each vertex
    // carries its own width, so a zero at the first row is a pinch
    // point on an otherwise visible ribbon.
    if !ribbon_mode && (!linewidth_px.is_finite() || linewidth_px <= 0.0) {
        return;
    }

    // ── Per-vertex markers, resolved per source row. ──
    //
    // Unlike the per-mark endpoint markers, these resolve at every
    // row of the mark so they can be data-mapped. In ribbon mode the
    // vertex's own linewidth / stroke colour drive the marker's size
    // default, fill fallback and outline width; otherwise the mark's
    // resolved values do.
    let vmarkers: Vec<Option<super::resolve::VertexMarkerSpec>> = if vmarker_ch.is_bound() {
        (0..mark.rows.len())
            .map(|k| {
                let i = mark.rows[k];
                let (lw_pt, col) = if ribbon_mode {
                    (
                        resolve_number_channel_or(
                            linewidth_ch,
                            linewidth_scale,
                            i,
                            ctx.theme
                                .plot
                                .geom
                                .line
                                .linewidth_pt
                                .unwrap_or(crate::plot::theme::DEFAULT_LINEWIDTH_PT),
                        ),
                        override_alpha(
                            resolve_color_channel(stroke_ch, stroke_scale, i),
                            resolve_number_channel(stroke_opacity_ch, stroke_opacity_scale, i),
                        )
                        .unwrap_or(stroke_color),
                    )
                } else {
                    (spec.linewidth_pt, stroke_color)
                };
                resolve_vertex_marker(&vmarker_ch, &vmarker_sc, i, lw_pt, col, ctx.shapes)
            })
            .collect()
    } else {
        Vec::new()
    };
    // Skip all per-vertex marker work when no row named a shape.
    let vm_active = vmarkers.iter().any(Option::is_some);

    // ── Per-vertex positions for this mark, split into runs. ──
    //
    // A row whose x or y doesn't resolve to a finite position ends
    // the run in progress and opens the next one, so the missing
    // value leaves a gap rather than a segment bridging the anchors
    // on either side of it.
    //
    // In ribbon mode each vertex additionally carries its own
    // half-width and colour, which densified interior points lerp
    // between their bracketing rows.
    let path_opts = PathOptions::split(2).with_color_space(stroke_space);
    let path_opts = if vm_active {
        // Vertex-marker stamping needs to find each surviving source
        // vertex in the densified run.
        path_opts.with_source_tracking()
    } else {
        path_opts
    };
    let runs = project_and_densify(ctx, mark.rows.len(), &path_opts, |k| {
        let i = mark.rows[k];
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
                    .line
                    .linewidth_pt
                    .unwrap_or(crate::plot::theme::DEFAULT_LINEWIDTH_PT),
            );
            VertexAttrs {
                // Clamp so a scale range reaching below zero pinches the
                // ribbon shut instead of flipping its shoulders.
                half_width_px: (pt_to_px(w_pt, ctx.dpi) * 0.5).max(0.0),
                color: override_alpha(
                    resolve_color_channel(stroke_ch, stroke_scale, i),
                    resolve_number_channel(stroke_opacity_ch, stroke_opacity_scale, i),
                )
                .unwrap_or(stroke_color),
            }
        });
        PathVertex {
            frac: [
                x_pos.map(&x_col.get(i), x_band),
                y_pos.map(&y_col.get(i), y_band),
                // Ternary's third weight; 0.0 when the geom carries no
                // `"z"` (the vertex lands on the a–b edge).
                z_col.map_or(0.0, |c| z_pos.map(&c.get(i), 0.0)),
            ],
            offset_px: (
                offset_px(x_offset_ch, x_offset_scale, i, ctx.dpi),
                offset_px(y_offset_ch, y_offset_scale, i, ctx.dpi),
            ),
            attrs,
        }
    });
    if runs.is_empty() {
        return;
    }

    // ── Rotation: per-mark angle around the centroid of finite
    // vertex positions. Computed from the run vertices (after band +
    // offset resolution, before clip / round) so clip and corner
    // rounding still happen in the unrotated frame and the rigid
    // line — every run of it — is then rotated as a whole around the
    // one centroid.
    let angle = resolve_angle_channel(angle_ch, angle_scale, i0);
    spec.xform = if angle == 0.0 {
        Affine::IDENTITY
    } else {
        let all = || runs.iter().flat_map(|r| r.points.iter());
        let n_pts = all().count() as f64;
        let cx = all().map(|p| p.x).sum::<f64>() / n_pts;
        let cy = all().map(|p| p.y).sum::<f64>() / n_pts;
        Affine::rotate_about(-angle, Point::new(cx, cy))
    };
    spec.corner_rounding = (corner_radius_pt > 0.0).then(|| {
        let max_angle_deg = resolve_number_channel_or(
            corner_max_angle_ch,
            corner_max_angle_scale,
            i0,
            f64::INFINITY,
        );
        CornerRounding {
            max_cut: pt_to_px(corner_radius_pt, ctx.dpi),
            max_angle_deg,
        }
    });

    // Endpoint clipping and endpoint markers belong to the mark's
    // terminals, not to every run's: only the first run opens the line
    // and only the last one closes it. Interior run ends are gap edges,
    // so their spec drops both terminals. The same rule applies to the
    // sub-runs a vertex-marker buffer trims a run into: only the
    // sub-runs touching the mark's true terminals keep them.
    let last_run = runs.len() - 1;
    for (ri, run) in runs.iter().enumerate() {
        // Arc-length trim radii around this run's buffered vertices,
        // keyed by position in the densified points.
        let cuts: Vec<(usize, f64)> = if vm_active {
            run.source
                .iter()
                .filter_map(|&(pi, k)| {
                    vmarkers[k].as_ref().and_then(|m| {
                        (m.buffer_pt > 0.0).then_some((pi, pt_to_px(m.buffer_pt, ctx.dpi)))
                    })
                })
                .collect()
        } else {
            Vec::new()
        };

        if ribbon_mode {
            // Sub-runs carry their widths / colours along; untrimmed,
            // the run itself is the single sub-run.
            type AttrSub<'a> = (
                std::borrow::Cow<'a, [Point]>,
                std::borrow::Cow<'a, [f64]>,
                std::borrow::Cow<'a, [crate::color::Color]>,
            );
            let subs: Vec<AttrSub<'_>> = if cuts.is_empty() {
                vec![(
                    std::borrow::Cow::Borrowed(&run.points[..]),
                    std::borrow::Cow::Borrowed(&run.widths[..]),
                    std::borrow::Cow::Borrowed(&run.colors[..]),
                )]
            } else {
                crate::primitives::clip_polyline_interior_with_attrs(
                    &run.points,
                    &run.widths,
                    &run.colors,
                    &cuts,
                    false,
                    stroke_space,
                )
                .into_iter()
                .map(|(p, w, c)| {
                    (
                        std::borrow::Cow::Owned(p),
                        std::borrow::Cow::Owned(w),
                        std::borrow::Cow::Owned(c),
                    )
                })
                .collect()
            };
            let last_sub = subs.len().saturating_sub(1);
            for (si, (pts, ws, cs)) in subs.iter().enumerate() {
                if pts.len() < 2 {
                    continue;
                }
                let mut run_spec = spec.clone();
                if ri != 0 || si != 0 {
                    run_spec.user_clip_start_pt = 0.0;
                    run_spec.start_marker.name.clear();
                }
                if ri != last_run || si != last_sub {
                    run_spec.user_clip_end_pt = 0.0;
                    run_spec.end_marker.name.clear();
                }
                if run_spec.dash_pattern.is_empty() {
                    draw_ribbon_mode_curve(
                        scene,
                        ctx.shapes,
                        ctx.dpi,
                        pts,
                        ws,
                        cs,
                        stroke_space,
                        &run_spec,
                        run_spec.xform,
                    );
                } else {
                    draw_dashed_ribbon_curve(
                        scene,
                        ctx.shapes,
                        ctx.dpi,
                        pts,
                        ws,
                        cs,
                        stroke_space,
                        &run_spec,
                        run_spec.xform,
                        ctx.theme
                            .plot
                            .geom
                            .point
                            .marker_outline_pt
                            .unwrap_or(crate::plot::theme::DEFAULT_MARKER_OUTLINE_PT),
                    );
                }
            }
        } else {
            let subs: Vec<std::borrow::Cow<'_, [Point]>> = if cuts.is_empty() {
                vec![std::borrow::Cow::Borrowed(&run.points[..])]
            } else {
                crate::primitives::clip_polyline_interior(&run.points, &cuts, false)
                    .into_iter()
                    .map(std::borrow::Cow::Owned)
                    .collect()
            };
            let last_sub = subs.len().saturating_sub(1);
            for (si, pts) in subs.iter().enumerate() {
                if pts.len() < 2 {
                    continue;
                }
                let mut run_spec = spec.clone();
                if ri != 0 || si != 0 {
                    run_spec.user_clip_start_pt = 0.0;
                    run_spec.start_marker.name.clear();
                }
                if ri != last_run || si != last_sub {
                    run_spec.user_clip_end_pt = 0.0;
                    run_spec.end_marker.name.clear();
                }
                // The shared helper handles endpoint clip, path
                // construction (straight or corner-rounded), start
                // marker, stroke (fast path or dashed-with-markers
                // walker), and end marker.
                draw_curve_outline(
                    scene,
                    ctx.shapes,
                    ctx.dpi,
                    ctx.theme
                        .plot
                        .geom
                        .point
                        .marker_outline_pt
                        .unwrap_or(crate::plot::theme::DEFAULT_MARKER_OUTLINE_PT),
                    pts,
                    &run_spec,
                );
            }
        }

        // Vertex markers stamp last so they paint over the stroke —
        // including over trim-created sub-run ends at their own
        // buffer boundary.
        if vm_active {
            for &(pi, k) in &run.source {
                if let Some(m) = &vmarkers[k] {
                    emit_vertex_marker(
                        scene,
                        run.points[pi],
                        m,
                        spec.xform,
                        ctx.shapes,
                        ctx.dpi,
                        pick,
                    );
                }
            }
        }
    }
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plot::value::LinetypeStep;
    use std::sync::Arc;

    use crate::color::Color;
    use crate::geometry::Rect;
    use crate::plot::geom::{linetype, DirectScaleResolver, Raw};
    use crate::plot::scale;
    use crate::scene::recording::{Op, RecordingScene};

    fn registry() -> crate::shape::ShapeRegistry {
        crate::shape::ShapeRegistry::with_builtins()
    }

    fn ctx<'a>(
        panel: Rect,
        shapes: &'a crate::shape::ShapeRegistry,
        scales: &'a DirectScaleResolver<'a>,
    ) -> GeomContext<'a> {
        GeomContext::new(panel, 96.0, shapes, scales)
    }

    #[test]
    fn stroke_style_endpoint_marker_outline_lands_at_requested_width() {
        // The marker's subpaths are stroked under `Affine::scale(size_px)`,
        // so the width has to invert that scale — otherwise the outline
        // thickens with the marker size and swallows the shape.
        let linewidth_pt = 1.5;
        let mut g = LineGeom::builder()
            .set("x", Raw(vec![0.1_f64, 0.9]))
            .set("y", Raw(vec![0.5_f64, 0.5]))
            .set("stroke", Color::new([0.0, 0.0, 1.0, 1.0]))
            .set("linewidth", linewidth_pt)
            .set("end_marker", "arrow-open")
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 200.0, 200.0), &shapes, &scales),
        );
        let expected = pt_to_px(linewidth_pt, 96.0);
        let widths: Vec<f64> = scene
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Stroke {
                    stroke, transform, ..
                } => {
                    let c = transform.as_coeffs();
                    Some(stroke.width * c[0].abs().max(c[3].abs()))
                }
                _ => None,
            })
            .collect();
        assert!(widths.len() > 1, "expected a body and a marker stroke");
        for w in widths {
            assert!(
                (w - expected).abs() < 1e-9,
                "effective stroke width {w} should be {expected}"
            );
        }
    }

    // ── build() validation ──

    #[test]
    fn angle_pivots_around_mark_centroid() {
        // Three vertices forming a triangle. Their centroid is (1, 1).
        // After a math-CCW rotation of π by the geom, every vertex
        // should map to its 180° reflection across the centroid.
        use std::f64::consts::PI;
        let mut g = LineGeom::builder()
            .set("x", vec![0.0_f64, 0.02, 0.0])
            .set("y", vec![0.0_f64, 0.0, 0.02])
            .set("stroke", Color::new([1.0, 0.0, 0.0, 1.0]))
            .set("angle", PI)
            .build();
        g.rebuild_diff_against_previous();
        let panel = Rect::new(0.0, 0.0, 100.0, 100.0);
        let shapes = registry();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(&mut scene, &ctx(panel, &shapes, &scales));
        let xform = scene
            .ops
            .iter()
            .find_map(|op| match op {
                Op::Stroke { transform, .. } => Some(*transform),
                _ => None,
            })
            .expect("stroke op");
        // Vertex positions in panel space: x in [0, 0.02] → [0, 2] px;
        // y_panel = 100 - y_frac * 100 → y in [98, 100]. Centroid:
        // ((0+2+0)/3, (100+100+98)/3) = (0.667, 99.333).
        let pivot = crate::geometry::Point::new(2.0 / 3.0, (100.0 + 100.0 + 98.0) / 3.0);
        let mapped = xform * pivot;
        // The pivot of an Affine::rotate_about(theta, pivot) maps to itself.
        assert!((mapped.x - pivot.x).abs() < 1e-6, "pivot.x = {}", mapped.x);
        assert!((mapped.y - pivot.y).abs() < 1e-6, "pivot.y = {}", mapped.y);
        // Vertex (0, 100) → after PI rotation about pivot → (2*px - 0,
        // 2*py - 100) = (1.333, 98.667).
        let v0 = xform * crate::geometry::Point::new(0.0, 100.0);
        assert!((v0.x - 2.0 * pivot.x).abs() < 1e-6, "v0.x = {}", v0.x);
        assert!(
            (v0.y - (2.0 * pivot.y - 100.0)).abs() < 1e-6,
            "v0.y = {}",
            v0.y
        );
    }

    #[test]
    fn angle_zero_produces_identity_xform() {
        let mut g = LineGeom::builder()
            .set("x", vec![0.0_f64, 0.5, 1.0])
            .set("y", vec![0.0_f64, 0.5, 0.0])
            .set("stroke", Color::new([1.0, 0.0, 0.0, 1.0]))
            .set("angle", 0.0_f64)
            .build();
        g.rebuild_diff_against_previous();
        let panel = Rect::new(0.0, 0.0, 100.0, 100.0);
        let shapes = registry();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(&mut scene, &ctx(panel, &shapes, &scales));
        let xform = scene
            .ops
            .iter()
            .find_map(|op| match op {
                Op::Stroke { transform, .. } => Some(*transform),
                _ => None,
            })
            .expect("stroke op");
        assert_eq!(xform.as_coeffs(), Affine::IDENTITY.as_coeffs());
    }

    #[test]
    fn builder_no_keys_synthesises_single_mark() {
        let g = LineGeom::builder()
            .set("x", vec![0.0_f64, 1.0, 2.0])
            .set("y", vec![0.0_f64, 1.0, 4.0])
            .build();
        assert_eq!(g.len(), 3);
        assert_eq!(g.mark_count(), 1);
    }

    #[test]
    fn builder_explicit_keys_define_marks() {
        let g = LineGeom::builder()
            .keys(vec!["A", "A", "B", "B"])
            .set("x", vec![0.0_f64, 1.0, 0.0, 1.0])
            .set("y", vec![0.0_f64, 1.0, 2.0, 3.0])
            .build();
        assert_eq!(g.len(), 4);
        assert_eq!(g.mark_count(), 2);
    }

    #[test]
    fn builder_non_contiguous_keys_bucket_correctly() {
        let g = LineGeom::builder()
            .keys(vec!["A", "B", "A", "C", "B"])
            .set("x", vec![0.0_f64, 1.0, 2.0, 3.0, 4.0])
            .set("y", vec![0.0_f64, 1.0, 2.0, 3.0, 4.0])
            .build();
        let marks = g.build_marks();
        assert_eq!(marks.len(), 3);
        assert_eq!(marks[0].first_row, 0);
        assert_eq!(marks[0].rows, vec![0, 2]);
        assert_eq!(marks[1].first_row, 1);
        assert_eq!(marks[1].rows, vec![1, 4]);
        assert_eq!(marks[2].first_row, 3);
        assert_eq!(marks[2].rows, vec![3]);
    }

    #[test]
    #[should_panic(expected = "missing required channel")]
    fn builder_missing_x_panics() {
        LineGeom::builder()
            .set("y", vec![1.0_f64, 2.0, 3.0])
            .build();
    }

    #[test]
    #[should_panic(expected = "must be data, not constant")]
    fn builder_x_constant_panics() {
        LineGeom::builder()
            .set("x", 5.0)
            .set("y", vec![1.0_f64])
            .build();
    }

    #[test]
    #[should_panic(expected = "does not match")]
    fn builder_mismatched_lengths_panic() {
        LineGeom::builder()
            .set("x", vec![0.0_f64, 1.0, 2.0])
            .set("y", vec![0.0_f64, 1.0])
            .build();
    }

    #[test]
    #[should_panic(expected = "even length")]
    fn builder_odd_length_linetype_constant_panics() {
        LineGeom::builder()
            .set("x", vec![0.0_f64, 1.0])
            .set("y", vec![0.0_f64, 1.0])
            .set(
                "linetype",
                Value::Linetype(Arc::from(vec![
                    LinetypeStep::Dash(1.0),
                    LinetypeStep::Gap(2.0),
                    LinetypeStep::Dash(3.0),
                ])),
            )
            .build();
    }

    #[test]
    fn builder_empty_linetype_is_solid_no_panic() {
        let _g = LineGeom::builder()
            .set("x", vec![0.0_f64, 1.0])
            .set("y", vec![0.0_f64, 1.0])
            .set("linetype", Value::Linetype(linetype::solid()))
            .build();
    }

    // ── Draw output ──

    fn no_scales<'a>() -> DirectScaleResolver<'a> {
        DirectScaleResolver::new()
    }

    fn red_solid() -> Color {
        Color::new([1.0, 0.0, 0.0, 1.0])
    }

    #[test]
    fn draw_one_mark_emits_one_stroke_op() {
        let mut g = LineGeom::builder()
            .set("x", vec![0.0_f64, 0.5, 1.0])
            .set("y", vec![0.0_f64, 1.0, 0.0])
            .set("stroke", red_solid())
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let c = ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales);
        let mut scene = RecordingScene::default();
        g.draw(&mut scene, &c);
        let strokes = scene
            .ops
            .iter()
            .filter(|op| matches!(op, Op::Stroke { .. }))
            .count();
        assert_eq!(strokes, 1);
    }

    #[test]
    fn draw_three_marks_emit_three_strokes_with_first_row_pick_ids() {
        // Per-mark pick id resolution: each mark gets the pick_id value
        // from its first row. Within-mark variation is silently ignored
        // (matches every other per-mark channel).
        let mut g = LineGeom::builder()
            .keys(vec!["A", "A", "B", "B", "C", "C"])
            .set("x", vec![0.0_f64, 1.0, 0.0, 1.0, 0.0, 1.0])
            .set("y", vec![0.0_f64, 1.0, 2.0, 3.0, 4.0, 5.0])
            .set("stroke", red_solid())
            .set("pick_id", vec![100_i64, 0, 200, 0, 300, 0])
            .build();
        g.rebuild_diff_against_previous();
        assert_eq!(g.mark_count(), 3);

        let shapes = registry();
        let scales = no_scales();
        let c = ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales);
        let mut scene = RecordingScene::default();
        g.draw(&mut scene, &c);
        let stroke_picks: Vec<u32> = scene
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Stroke {
                    pick_id: crate::pick::PickId::Id(n),
                    ..
                } => Some(*n),
                _ => None,
            })
            .collect();
        assert_eq!(stroke_picks, vec![100, 200, 300]);
    }

    #[test]
    fn constant_linewidth_converts_pt_to_px() {
        let mut g = LineGeom::builder()
            .set("x", vec![0.0_f64, 1.0])
            .set("y", vec![0.0_f64, 1.0])
            .set("stroke", red_solid())
            .set("linewidth", 2.0_f64)
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let c = ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales);
        let mut scene = RecordingScene::default();
        g.draw(&mut scene, &c);
        let widths: Vec<f64> = scene
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Stroke { stroke, .. } => Some(stroke.width),
                _ => None,
            })
            .collect();
        assert_eq!(widths.len(), 1);
        assert!((widths[0] - 2.0 * 96.0 / 72.0).abs() < 1e-9);
    }

    #[test]
    fn within_mark_linewidth_divergence_upgrades_to_mesh() {
        // Variance in `linewidth` triggers a per-vertex
        // ribbon-mesh upgrade. The stroke fast-path is bypassed; one
        // DrawMesh op carries the per-vertex half-widths.
        let mut g = LineGeom::builder()
            .keys(vec!["A", "A"])
            .set("x", vec![0.0_f64, 1.0])
            .set("y", vec![0.0_f64, 1.0])
            .set("linewidth", vec![4.0_f64, 12.0])
            .set("stroke", red_solid())
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let c = ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales);
        let mut scene = RecordingScene::default();
        g.draw(&mut scene, &c);
        // No stroke ops — the body upgraded to a mesh.
        let strokes = scene
            .ops
            .iter()
            .filter(|op| matches!(op, Op::Stroke { .. }))
            .count();
        assert_eq!(strokes, 0);
        let meshes: Vec<&crate::mesh::Mesh> = scene
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::DrawMesh { mesh, .. } => Some(mesh),
                _ => None,
            })
            .collect();
        assert_eq!(meshes.len(), 1);
        // The first vertex sits on the centerline at row 0's position,
        // displaced by row 0's half-width along the perpendicular. The
        // perpendicular displacement magnitude equals the row 0
        // half-width = 2 pt × 96/72 = 8/3 px.
        // We just confirm the mesh has at least 4 vertices (two pairs
        // of left/right offsets, one per data row).
        assert!(meshes[0].vertices.len() >= 4);
    }

    #[test]
    fn linetype_constant_produces_dash_pattern() {
        let mut g = LineGeom::builder()
            .set("x", vec![0.0_f64, 1.0])
            .set("y", vec![0.0_f64, 1.0])
            .set("stroke", red_solid())
            .set("linetype", Value::Linetype(linetype::dashed()))
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let c = ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales);
        let mut scene = RecordingScene::default();
        g.draw(&mut scene, &c);
        for op in &scene.ops {
            if let Op::Stroke { stroke, .. } = op {
                let dashes = &stroke.dash_pattern;
                assert!(!dashes.is_empty(), "expected dashes set");
                // dashed() = [6, 4] line-width units on the 1.0 pt
                // default linewidth.
                let expected_a = 6.0 * 96.0 / 72.0;
                let expected_b = 4.0 * 96.0 / 72.0;
                assert!((dashes[0] - expected_a).abs() < 1e-9);
                assert!((dashes[1] - expected_b).abs() < 1e-9);
                return;
            }
        }
        panic!("no stroke op emitted");
    }

    #[test]
    fn dash_offset_shifts_phase() {
        let mut g = LineGeom::builder()
            .set("x", vec![0.0_f64, 1.0])
            .set("y", vec![0.0_f64, 1.0])
            .set("stroke", red_solid())
            .set("linetype", Value::Linetype(linetype::dashed()))
            .set("dash_offset", 3.0_f64)
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let c = ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales);
        let mut scene = RecordingScene::default();
        g.draw(&mut scene, &c);
        for op in &scene.ops {
            if let Op::Stroke { stroke, .. } = op {
                let expected_offset = 3.0 * 96.0 / 72.0;
                assert!((stroke.dash_offset - expected_offset).abs() < 1e-9);
                return;
            }
        }
        panic!("no stroke op emitted");
    }

    #[test]
    fn dash_offset_no_effect_when_solid() {
        let mut g = LineGeom::builder()
            .set("x", vec![0.0_f64, 1.0])
            .set("y", vec![0.0_f64, 1.0])
            .set("stroke", red_solid())
            .set("dash_offset", 5.0_f64)
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let c = ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales);
        let mut scene = RecordingScene::default();
        g.draw(&mut scene, &c);
        for op in &scene.ops {
            if let Op::Stroke { stroke, .. } = op {
                assert!(stroke.dash_pattern.is_empty());
                return;
            }
        }
        panic!("no stroke op emitted");
    }

    #[test]
    fn linetype_scale_per_mark_resolution() {
        let s = scale::ordinal(["A", "B"]).range_linetypes([linetype::solid(), linetype::dashed()]);
        let resolver = DirectScaleResolver::new().with("linetype", &s);

        let mut g = LineGeom::builder()
            .keys(vec!["A", "A", "B", "B"])
            .set("x", vec![0.0_f64, 1.0, 0.0, 1.0])
            .set("y", vec![0.0_f64, 1.0, 2.0, 3.0])
            .set("linetype", vec!["A", "A", "B", "B"])
            .set("stroke", red_solid())
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let c = ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &resolver);
        let mut scene = RecordingScene::default();
        g.draw(&mut scene, &c);

        let dash_patterns: Vec<Vec<f64>> = scene
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Stroke { stroke, .. } => Some(stroke.dash_pattern.iter().copied().collect()),
                _ => None,
            })
            .collect();
        assert_eq!(dash_patterns.len(), 2);
        assert!(dash_patterns[0].is_empty());
        // dashed() = [6, 4] line-width units on the 1.0 pt default.
        let expected_a = 6.0 * 96.0 / 72.0;
        let expected_b = 4.0 * 96.0 / 72.0;
        assert!((dash_patterns[1][0] - expected_a).abs() < 1e-9);
        assert!((dash_patterns[1][1] - expected_b).abs() < 1e-9);
    }

    // ── Marker linetype (C.2) ──

    /// Build a marker-only linetype: stamp the named shape, advance by
    /// `gap_pt`, repeat.
    fn marker_pattern(name: &str, gap_pt: f64) -> std::sync::Arc<[LinetypeStep]> {
        linetype::pattern([linetype::marker(name), linetype::gap(gap_pt)])
    }

    #[test]
    fn linetype_solid_emits_one_stroke_op_no_markers() {
        let mut g = LineGeom::builder()
            .set("x", Raw(vec![0.0_f64, 1.0]))
            .set("y", Raw(vec![0.5_f64, 0.5]))
            .set("stroke", red_solid())
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let c = ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales);
        let mut scene = RecordingScene::default();
        g.draw(&mut scene, &c);
        let strokes = scene
            .ops
            .iter()
            .filter(|op| matches!(op, Op::Stroke { .. }))
            .count();
        let fills = scene
            .ops
            .iter()
            .filter(|op| matches!(op, Op::Fill { .. }))
            .count();
        assert_eq!(strokes, 1);
        assert_eq!(fills, 0);
    }

    #[test]
    fn linetype_pure_dashes_uses_fast_path_one_stroke_op() {
        let mut g = LineGeom::builder()
            .set("x", Raw(vec![0.0_f64, 1.0]))
            .set("y", Raw(vec![0.5_f64, 0.5]))
            .set("stroke", red_solid())
            .set("linetype", Value::Linetype(linetype::dashed()))
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let c = ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales);
        let mut scene = RecordingScene::default();
        g.draw(&mut scene, &c);
        let strokes: Vec<_> = scene
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Stroke { stroke, .. } => Some(stroke.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(strokes.len(), 1, "fast path: one stroke op");
        assert!(
            !strokes[0].dash_pattern.is_empty(),
            "kurbo dash pattern set"
        );
    }

    #[test]
    fn linetype_marker_pattern_emits_marker_fills() {
        // 100-px polyline, linewidth 4 pt = 4*96/72 ≈ 5.333 px, gap 5 pt
        // = 5*96/72 ≈ 6.667 px → period ≈ 12.0 px → ~8 markers fit.
        let mut g = LineGeom::builder()
            .set("x", Raw(vec![0.0_f64, 100.0]))
            .set("y", Raw(vec![50.0, 50.0]))
            .set("stroke", red_solid())
            .set("linewidth", 4.0_f64)
            .set("linetype", Value::Linetype(marker_pattern("circle", 5.0)))
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let c = ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales);
        let mut scene = RecordingScene::default();
        g.draw(&mut scene, &c);
        let fills = scene
            .ops
            .iter()
            .filter(|op| matches!(op, Op::Fill { .. }))
            .count();
        let strokes: Vec<_> = scene
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Stroke { stroke, .. } => Some(stroke.clone()),
                _ => None,
            })
            .collect();
        // The line itself emits no stroke ops on the marker-only
        // path (no Dash entries). Every stroke op present comes from
        // the marker's own outline (the "circle" shape registers as
        // Fill-style, so no marker outlines unless we add a default
        // thin stroke — which we don't).
        assert!(fills >= 6, "expected several marker fills, got {fills}");
        // No kurbo dash pattern in any emitted stroke (we walked
        // the pattern manually).
        for s in &strokes {
            assert!(
                s.dash_pattern.is_empty(),
                "marker walker should not emit kurbo dashes"
            );
        }
    }

    #[test]
    fn linetype_marker_glyph_shape_emits_draw_glyphs() {
        // A glyph-shape linetype marker should walk the polyline and
        // emit a DrawGlyphs op per stamp (instead of a Fill op).
        let blob = crate::brush::Blob::new(std::sync::Arc::new(Vec::<u8>::new()));
        let font = crate::scene::Font::new(blob, 0);
        let em_bbox = crate::geometry::Rect::new(0.0, 0.0, 1.0, 1.0);
        let em_origin = crate::geometry::Point::new(0.0, 0.8);
        let glyph_shape =
            crate::shape::Shape::glyph(font, 1, em_bbox, em_origin, crate::geometry::Point::ZERO);
        let mut shapes = registry();
        shapes.insert("glyph-stamp", glyph_shape);

        let mut g = LineGeom::builder()
            .set("x", Raw(vec![0.0_f64, 100.0]))
            .set("y", Raw(vec![50.0, 50.0]))
            .set("stroke", red_solid())
            .set("linewidth", 4.0_f64)
            .set(
                "linetype",
                Value::Linetype(marker_pattern("glyph-stamp", 5.0)),
            )
            .build();
        g.rebuild_diff_against_previous();
        let scales = no_scales();
        let c = ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales);
        let mut scene = RecordingScene::default();
        g.draw(&mut scene, &c);

        let glyph_count = scene
            .ops
            .iter()
            .filter(|op| matches!(op, Op::DrawGlyphs(_)))
            .count();
        let fill_count = scene
            .ops
            .iter()
            .filter(|op| matches!(op, Op::Fill { .. }))
            .count();
        assert!(
            glyph_count >= 3,
            "expected several glyph stamps, got {glyph_count}"
        );
        assert_eq!(fill_count, 0, "glyph marker path should not emit Fill ops");
    }

    #[test]
    fn linetype_marker_consumes_linewidth_of_arc() {
        // With linewidth = 4 pt and gap = 5 units at 96 dpi:
        //   linewidth_px = 4 * 96/72 ≈ 5.333
        //   gap_px       = 5 * linewidth_px ≈ 26.667
        //   period_px    = 32.0
        // Markers should be 32 px apart (center-to-center) along the
        // line — measured between consecutive fill ops' translation
        // components.
        let mut g = LineGeom::builder()
            .set("x", Raw(vec![0.0_f64, 100.0]))
            .set("y", Raw(vec![50.0, 50.0]))
            .set("stroke", red_solid())
            .set("linewidth", 4.0_f64)
            .set("linetype", Value::Linetype(marker_pattern("circle", 5.0)))
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let c = ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales);
        let mut scene = RecordingScene::default();
        g.draw(&mut scene, &c);
        let translations: Vec<f64> = scene
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Fill { transform, .. } => Some(transform.translation().x),
                _ => None,
            })
            .collect();
        assert!(translations.len() >= 3);
        // The period is (1 + 5) units × the linewidth.
        let expected_period = 6.0 * 4.0 * 96.0 / 72.0;
        for w in translations.windows(2) {
            let delta = w[1] - w[0];
            assert!(
                (delta - expected_period).abs() < 1e-6,
                "marker spacing {delta} ≠ expected {expected_period}",
            );
        }
    }

    #[test]
    fn linetype_marker_rotates_to_tangent() {
        // Polyline along +y at panel-x = 50 px → tangent direction
        // (0, +y). The Affine should carry a 90° rotation in screen
        // frame (sin = 1, cos = 0).
        let mut g = LineGeom::builder()
            .set("x", Raw(vec![50.0, 50.0]))
            .set("y", Raw(vec![100.0, 0.0])) // (y_pixel 100 → 0 means line goes down→up in panel; we just want a +y direction)
            .set("stroke", red_solid())
            .set("linewidth", 4.0_f64)
            .set("linetype", Value::Linetype(marker_pattern("circle", 5.0)))
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let c = ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales);
        let mut scene = RecordingScene::default();
        g.draw(&mut scene, &c);
        let coeffs = scene
            .ops
            .iter()
            .find_map(|op| match op {
                Op::Fill { transform, .. } => Some(transform.as_coeffs()),
                _ => None,
            })
            .expect("at least one marker fill");
        // Expected linear part: translate * rotate(theta) *
        // scale(linewidth_px / shape.bounding_box().height()). The
        // per-shape height division ensures the marker's local y-extent
        // matches linewidth exactly. For the builtin circle the local
        // bbox is 1.6 × 1.6 (radius 0.8). For raw input the line in
        // panel space runs (50, 0) -> (50, 100) — tangent (0, +y) screen
        // -down. rotate(atan2(1, 0)) = rotate(π/2). Linear part = R(π/2)
        // * scale(s). coeffs are [a, b, c, d, e, f] where matrix is
        // [[a, c], [b, d]] (kurbo convention). R(π/2) * scale(s) =
        // [[0, -s], [s, 0]] → a=0, b=s, c=-s, d=0.
        let linewidth_px = 4.0 * 96.0 / 72.0;
        let circle_bbox_h = 1.6;
        let s = linewidth_px / circle_bbox_h;
        assert!(coeffs[0].abs() < 1e-9, "a ≈ 0, got {}", coeffs[0]);
        assert!((coeffs[1] - s).abs() < 1e-9, "b ≈ s, got {}", coeffs[1]);
        assert!((coeffs[2] + s).abs() < 1e-9, "c ≈ -s, got {}", coeffs[2]);
        assert!(coeffs[3].abs() < 1e-9, "d ≈ 0, got {}", coeffs[3]);
    }

    #[test]
    fn linetype_marker_fill_defaults_to_stroke_color() {
        let stroke = red_solid();
        let mut g = LineGeom::builder()
            .set("x", Raw(vec![0.0_f64, 100.0]))
            .set("y", Raw(vec![50.0, 50.0]))
            .set("stroke", stroke)
            .set("linewidth", 4.0_f64)
            .set("linetype", Value::Linetype(marker_pattern("circle", 5.0)))
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let c = ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales);
        let mut scene = RecordingScene::default();
        g.draw(&mut scene, &c);
        let fill_colors: Vec<_> = scene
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
        assert!(!fill_colors.is_empty());
        for c in fill_colors {
            assert_eq!(c, stroke, "marker fill defaults to stroke color");
        }
    }

    #[test]
    fn linetype_fill_channel_overrides_marker_color() {
        let stroke = red_solid();
        let blue = Color::new([0.0, 0.0, 1.0, 1.0]);
        let mut g = LineGeom::builder()
            .set("x", Raw(vec![0.0_f64, 100.0]))
            .set("y", Raw(vec![50.0, 50.0]))
            .set("stroke", stroke)
            .set("fill", blue)
            .set("linewidth", 4.0_f64)
            .set("linetype", Value::Linetype(marker_pattern("circle", 5.0)))
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let c = ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales);
        let mut scene = RecordingScene::default();
        g.draw(&mut scene, &c);
        let fill_color = scene
            .ops
            .iter()
            .find_map(|op| match op {
                Op::Fill {
                    brush: crate::brush::Brush::Solid(c),
                    ..
                } => Some(*c),
                _ => None,
            })
            .expect("at least one marker fill");
        assert_eq!(fill_color, blue);
    }

    #[test]
    fn linetype_mixed_dash_and_marker() {
        // Pattern: 5pt dash, 2pt gap, circle, 4pt gap; linewidth 2pt.
        // Both stroke and fill ops should appear.
        let pat = linetype::pattern([
            linetype::dash(5.0),
            linetype::gap(2.0),
            linetype::marker("circle"),
            linetype::gap(4.0),
        ]);
        let mut g = LineGeom::builder()
            .set("x", Raw(vec![0.0_f64, 200.0]))
            .set("y", Raw(vec![50.0, 50.0]))
            .set("stroke", red_solid())
            .set("linewidth", 2.0_f64)
            .set("linetype", Value::Linetype(pat))
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let c = ctx(Rect::new(0.0, 0.0, 200.0, 100.0), &shapes, &scales);
        let mut scene = RecordingScene::default();
        g.draw(&mut scene, &c);
        let fills = scene
            .ops
            .iter()
            .filter(|op| matches!(op, Op::Fill { .. }))
            .count();
        let strokes = scene
            .ops
            .iter()
            .filter(|op| matches!(op, Op::Stroke { .. }))
            .count();
        assert!(fills > 0, "markers emit fills");
        assert!(strokes > 0, "dashes emit strokes");
    }

    #[test]
    fn linetype_marker_on_rounded_corner_follows_path() {
        // L-shape with corner rounding → markers walk the rounded
        // curve. We can't assert exact positions but we can check that
        // marker count for a rounded path is greater than 0 (i.e., the
        // walker successfully sampled the curved geometry).
        let mut g = LineGeom::builder()
            .set("x", Raw(vec![0.0_f64, 50.0, 50.0]))
            .set("y", Raw(vec![50.0, 50.0, 100.0]))
            .set("stroke", red_solid())
            .set("linewidth", 3.0_f64)
            .set("corner_radius", 10.0_f64)
            .set("linetype", Value::Linetype(marker_pattern("circle", 4.0)))
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let c = ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales);
        let mut scene = RecordingScene::default();
        g.draw(&mut scene, &c);
        let fills = scene
            .ops
            .iter()
            .filter(|op| matches!(op, Op::Fill { .. }))
            .count();
        assert!(fills > 0, "marker walker handled the rounded path");
    }

    #[test]
    fn cap_join_constants() {
        let mut g = LineGeom::builder()
            .set("x", vec![0.0_f64, 1.0])
            .set("y", vec![0.0_f64, 1.0])
            .set("stroke", red_solid())
            .set("cap", Value::String(Arc::from("round")))
            .set("join", Value::String(Arc::from("bevel")))
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let c = ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales);
        let mut scene = RecordingScene::default();
        g.draw(&mut scene, &c);
        for op in &scene.ops {
            if let Op::Stroke { stroke, .. } = op {
                assert!(matches!(stroke.start_cap, Cap::Round));
                assert!(matches!(stroke.end_cap, Cap::Round));
                assert!(matches!(stroke.join, Join::Bevel));
                return;
            }
        }
        panic!("no stroke op emitted");
    }

    #[test]
    fn no_stroke_channel_means_no_draw() {
        // Stroke default cleared: the channel-or-nothing semantic.
        let mut theme = crate::plot::theme::Theme::default();
        theme.plot.geom.line.stroke = None;
        let mut g = LineGeom::builder()
            .set("x", vec![0.0_f64, 1.0])
            .set("y", vec![0.0_f64, 1.0])
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let c = ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales).with_theme(&theme);
        let mut scene = RecordingScene::default();
        g.draw(&mut scene, &c);
        let strokes = scene
            .ops
            .iter()
            .filter(|op| matches!(op, Op::Stroke { .. }))
            .count();
        assert_eq!(strokes, 0);
    }

    #[test]
    fn nonfinite_vertex_splits_the_line() {
        // The NaN row breaks the mark in two: rows 0-1 and rows 3-4 are
        // stroked independently, with no segment bridging the gap.
        let mut g = LineGeom::builder()
            .set("x", Raw(vec![0.0_f64, 0.25, 0.5, 0.75, 1.0]))
            .set("y", Raw(vec![0.5_f64, 0.5, f64::NAN, 0.5, 0.5]))
            .set("stroke", red_solid())
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let c = ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales);
        let mut scene = RecordingScene::default();
        g.draw(&mut scene, &c);
        let paths = stroke_paths(&scene);
        assert_eq!(paths.len(), 2);
        let first = path_points(&paths[0]);
        let second = path_points(&paths[1]);
        assert_eq!(first.len(), 2);
        assert_eq!(second.len(), 2);
        assert!((first[0].x - 0.0).abs() < 1e-6);
        assert!((first[1].x - 25.0).abs() < 1e-6);
        assert!((second[0].x - 75.0).abs() < 1e-6);
        assert!((second[1].x - 100.0).abs() < 1e-6);
    }

    #[test]
    fn split_run_of_one_vertex_draws_nothing() {
        // Single anchors on either side of the gap have nothing to
        // connect to, so neither side produces a stroke.
        let mut g = LineGeom::builder()
            .set("x", vec![0.0_f64, 0.5, 1.0])
            .set("y", vec![0.0_f64, f64::NAN, 1.0])
            .set("stroke", red_solid())
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let c = ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales);
        let mut scene = RecordingScene::default();
        g.draw(&mut scene, &c);
        assert_eq!(stroke_paths(&scene).len(), 0);
    }

    #[test]
    fn split_line_markers_stay_at_the_mark_terminals() {
        // Endpoint markers belong to the whole mark: one at the very
        // start, one at the very end, none at the gap edges.
        let mut g = LineGeom::builder()
            .set("x", Raw(vec![0.0_f64, 0.25, 0.5, 0.75, 1.0]))
            .set("y", Raw(vec![0.5_f64, 0.5, f64::NAN, 0.5, 0.5]))
            .set("stroke", red_solid())
            .set("start_marker", "arrow-closed")
            .set("end_marker", "arrow-closed")
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let c = ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales);
        let mut scene = RecordingScene::default();
        g.draw(&mut scene, &c);
        let mut strokes_seen = 0;
        let mut fill_positions = Vec::new();
        for op in &scene.ops {
            match op {
                Op::Stroke { .. } => strokes_seen += 1,
                Op::Fill { .. } => fill_positions.push(strokes_seen),
                _ => {}
            }
        }
        assert_eq!(strokes_seen, 2);
        // One marker before any stroke, one after both.
        assert_eq!(fill_positions, vec![0, 2]);
    }

    #[test]
    fn nonfinite_vertex_splits_ribbon_mode_mesh() {
        // Varying linewidth routes through the mesh path; the gap has to
        // split that too rather than tessellating across it.
        let mut g = LineGeom::builder()
            .set("x", Raw(vec![0.0_f64, 0.25, 0.5, 0.75, 1.0]))
            .set("y", Raw(vec![0.5_f64, 0.5, f64::NAN, 0.5, 0.5]))
            .set("stroke", red_solid())
            .set("linewidth", Raw(vec![1.0_f64, 3.0, 3.0, 5.0, 7.0]))
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let c = ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales);
        let mut scene = RecordingScene::default();
        g.draw(&mut scene, &c);
        assert_eq!(mesh_ops(&scene).len(), 2);
    }

    // ── Diff at mark level ──

    #[test]
    fn diff_marks_enter_on_first_draw() {
        let mut g = LineGeom::builder()
            .keys(vec!["A", "A", "B", "B"])
            .set("x", vec![0.0_f64, 1.0, 0.0, 1.0])
            .set("y", vec![0.0_f64, 1.0, 2.0, 3.0])
            .build();
        g.rebuild_diff_against_previous();
        assert_eq!(g.state.enter.len(), 2);
        assert_eq!(g.state.exit.len(), 0);
    }

    #[test]
    fn diff_marks_exit_when_mark_removed() {
        let mut g = LineGeom::builder()
            .keys(vec!["A", "A", "B", "B"])
            .set("x", vec![0.0_f64, 1.0, 0.0, 1.0])
            .set("y", vec![0.0_f64, 1.0, 2.0, 3.0])
            .build();
        g.rebuild_diff_against_previous();
        g.update(|b| {
            b.keys(vec!["A", "A"]);
            b.set("x", vec![0.0_f64, 1.0]);
            b.set("y", vec![0.0_f64, 1.0]);
        });
        g.rebuild_diff_against_previous();
        assert_eq!(
            g.state.exit.len(),
            1,
            "expected 1 exit (B), got {:?}",
            g.state.exit
        );
        assert!(g.state.exit[0].key_eq(&Value::String(Arc::from("B"))));
    }

    // ── Primitive enhancement channels ──

    fn stroke_path(scene: &RecordingScene) -> Option<crate::path::Path> {
        scene.ops.iter().find_map(|op| match op {
            Op::Stroke { path, .. } => Some(path.clone()),
            _ => None,
        })
    }

    fn stroke_paths(scene: &RecordingScene) -> Vec<crate::path::Path> {
        scene
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Stroke { path, .. } => Some(path.clone()),
                _ => None,
            })
            .collect()
    }

    fn path_points(path: &crate::path::Path) -> Vec<Point> {
        path.elements()
            .iter()
            .filter_map(|el| match el {
                crate::path::PathEl::MoveTo(p) | crate::path::PathEl::LineTo(p) => Some(*p),
                _ => None,
            })
            .collect()
    }

    fn count_curves(path: &crate::path::Path) -> usize {
        path.elements()
            .iter()
            .filter(|el| matches!(el, crate::path::PathEl::CurveTo(_, _, _)))
            .count()
    }

    #[test]
    fn corner_radius_produces_curves_at_each_vertex() {
        // A 4-vertex zigzag has 2 interior joins → 2 fillets.
        let mut g = LineGeom::builder()
            .set("x", vec![0.0_f64, 0.3, 0.6, 0.9])
            .set("y", vec![0.0_f64, 0.5, 0.0, 0.5])
            .set("stroke", red_solid())
            .set("corner_radius", 5.0_f64)
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let c = ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales);
        let mut scene = RecordingScene::default();
        g.draw(&mut scene, &c);
        let path = stroke_path(&scene).expect("stroke");
        assert_eq!(count_curves(&path), 2);
    }

    #[test]
    fn corner_radius_zero_keeps_path_polyline() {
        let mut g = LineGeom::builder()
            .set("x", vec![0.0_f64, 0.3, 0.6])
            .set("y", vec![0.0_f64, 0.5, 0.0])
            .set("stroke", red_solid())
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        let path = stroke_path(&scene).expect("stroke");
        assert_eq!(count_curves(&path), 0);
    }

    #[test]
    fn corner_max_angle_below_interior_skips_rounding() {
        // L-shape with one 90° corner. max_angle_deg = 80 → corner is
        // above threshold → not rounded. max_angle_deg = 95 → rounded.
        let pts_x: Vec<f64> = vec![0.0, 0.5, 0.5];
        let pts_y: Vec<f64> = vec![0.5, 0.5, 1.0];
        let mut g = LineGeom::builder()
            .set("x", Raw(pts_x.clone()))
            .set("y", Raw(pts_y.clone()))
            .set("stroke", red_solid())
            .set("corner_radius", 5.0_f64)
            .set("corner_max_angle", 80.0_f64)
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        let path = stroke_path(&scene).expect("stroke");
        assert_eq!(
            count_curves(&path),
            0,
            "80° threshold should reject 90° corners"
        );

        // Same shape with looser threshold rounds.
        let mut g2 = LineGeom::builder()
            .set("x", Raw(pts_x))
            .set("y", Raw(pts_y))
            .set("stroke", red_solid())
            .set("corner_radius", 5.0_f64)
            .set("corner_max_angle", 95.0_f64)
            .build();
        g2.rebuild_diff_against_previous();
        let mut scene2 = RecordingScene::default();
        g2.draw(
            &mut scene2,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        let path2 = stroke_path(&scene2).expect("stroke");
        assert_eq!(
            count_curves(&path2),
            1,
            "95° threshold should accept 90° corners"
        );
    }

    #[test]
    fn clip_start_radius_trims_first_segment() {
        // Polyline from (0,0) to (100,0). clip_start_radius = 20 (pt) =
        // 20*96/72 ≈ 26.67 px. The trimmed polyline should start at
        // (26.67, 0).
        let mut g = LineGeom::builder()
            .set("x", Raw(vec![0.0_f64, 1.0]))
            .set("y", Raw(vec![0.5_f64, 0.5]))
            .set("stroke", red_solid())
            .set("clip_start_radius", 20.0_f64)
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        let path = stroke_path(&scene).expect("stroke");
        // First element is MoveTo at the trim point.
        match path.elements().first() {
            Some(crate::path::PathEl::MoveTo(p)) => {
                let expected = 20.0 * 96.0 / 72.0;
                assert!((p.x - expected).abs() < 1e-6, "start.x = {}", p.x);
            }
            other => panic!("expected MoveTo, got {other:?}"),
        }
    }

    // ── Endpoint markers ──

    fn horizontal_line_with(
        extra: impl FnOnce(&mut crate::plot::geom::GeomBuilder<LineGeom>),
    ) -> LineGeom {
        let mut b = LineGeom::builder();
        b.set("x", Raw(vec![0.0_f64, 1.0]))
            .set("y", Raw(vec![0.5_f64, 0.5]))
            .set("stroke", red_solid())
            .set("linewidth", 2.0_f64);
        extra(&mut b);
        let mut g = b.build();
        g.rebuild_diff_against_previous();
        g
    }

    fn draw_into(g: &LineGeom) -> RecordingScene {
        let shapes = registry();
        let scales = no_scales();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        scene
    }

    fn fills_before_stroke(scene: &RecordingScene) -> Vec<Affine> {
        let mut out = Vec::new();
        for op in &scene.ops {
            match op {
                Op::Fill { transform, .. } => out.push(*transform),
                Op::Stroke { .. } => break,
                _ => {}
            }
        }
        out
    }

    fn fills_after_stroke(scene: &RecordingScene) -> Vec<Affine> {
        let mut seen_stroke = false;
        let mut out = Vec::new();
        for op in &scene.ops {
            match op {
                Op::Stroke { .. } => seen_stroke = true,
                Op::Fill { transform, .. } if seen_stroke => out.push(*transform),
                _ => {}
            }
        }
        out
    }

    #[test]
    fn line_endpoint_marker_unset_emits_no_extra_ops() {
        let g = horizontal_line_with(|_| {});
        let scene = draw_into(&g);
        let fills = scene
            .ops
            .iter()
            .filter(|op| matches!(op, Op::Fill { .. }))
            .count();
        assert_eq!(fills, 0);
    }

    #[test]
    fn line_end_marker_anchor_lands_at_last_vertex() {
        // Auto-clip lands the arrow tip at the original endpoint; the
        // anchor (back of the arrow body) sits `size_pt × 1.0` short
        // of it.
        let g = horizontal_line_with(|b| {
            b.set("end_marker", "arrow-closed")
                .set("end_marker_size", 10.0_f64);
        });
        let scene = draw_into(&g);
        let xforms = fills_after_stroke(&scene);
        assert!(!xforms.is_empty());
        let anchor = xforms[0] * Point::new(-1.0, 0.0);
        let size_px = 10.0 * 96.0 / 72.0;
        assert!((anchor.x - (100.0 - size_px)).abs() < 1e-6);
        assert!((anchor.y - 50.0).abs() < 1e-6);
    }

    #[test]
    fn line_start_marker_emitted_before_stroke() {
        // For self-intersecting polylines the start marker must sit
        // under later segments — verify it appears before the stroke
        // op in the recording. Auto-clip places the anchor `size_pt`
        // forward of the original first vertex.
        let g = horizontal_line_with(|b| {
            b.set("start_marker", "arrow-closed")
                .set("start_marker_size", 10.0_f64);
        });
        let scene = draw_into(&g);
        let stroke_idx = scene
            .ops
            .iter()
            .position(|op| matches!(op, Op::Stroke { .. }))
            .expect("stroke op");
        let fill_idx = scene
            .ops
            .iter()
            .position(|op| matches!(op, Op::Fill { .. }))
            .expect("start-marker fill");
        assert!(
            fill_idx < stroke_idx,
            "start marker fill (idx {fill_idx}) must precede stroke (idx {stroke_idx})"
        );
        let xf = fills_before_stroke(&scene)[0];
        let anchor = xf * Point::new(-1.0, 0.0);
        let size_px = 10.0 * 96.0 / 72.0;
        assert!((anchor.x - size_px).abs() < 1e-6);
        assert!((anchor.y - 50.0).abs() < 1e-6);
    }

    #[test]
    fn line_marker_size_default_is_three_times_linewidth() {
        // linewidth = 2pt → marker default = 6pt = 8px at 96 dpi.
        let g = horizontal_line_with(|b| {
            b.set("end_marker", "arrow-closed");
        });
        let scene = draw_into(&g);
        let xf = fills_after_stroke(&scene)[0];
        let coeffs = xf.as_coeffs();
        let det = coeffs[0] * coeffs[3] - coeffs[1] * coeffs[2];
        let expected = 6.0 * 96.0 / 72.0;
        assert!((det.abs() - expected * expected).abs() < 1e-6);
    }

    #[test]
    fn line_marker_size_relative_multiplies_linewidth() {
        // linewidth = 2 pt, rel(4.0) → marker size = 8 pt at 96 dpi.
        let g = horizontal_line_with(|b| {
            b.set("end_marker", "arrow-closed")
                .set("end_marker_size", crate::plot::value::rel(4.0));
        });
        let scene = draw_into(&g);
        let xf = fills_after_stroke(&scene)[0];
        let coeffs = xf.as_coeffs();
        let det = coeffs[0] * coeffs[3] - coeffs[1] * coeffs[2];
        let expected = 8.0 * 96.0 / 72.0;
        assert!((det.abs() - expected * expected).abs() < 1e-6);
    }

    #[test]
    fn line_marker_direction_is_chord_toward_original_endpoint() {
        // L-shaped polyline in Raw fractions:
        //   Raw (0, 1) → panel (0, 0)   first
        //   Raw (1, 1) → panel (100, 0) middle
        //   Raw (1, 0) → panel (100, 100) last
        // (Raw y is flipped: panel.y = panel.y1 - y_frac * panel_h, so
        // Raw y=1 → panel y=0; Raw y=0 → panel y=100.)
        //
        // `clip_end_radius_pt = 80` + auto-clip `1.0 × 10 = 10 pt`
        // ⇒ effective trim 90 pt = 120 px. Walking back from
        // (100, 100), the last segment (length 100) is fully
        // consumed; we continue into the first edge. The exit point
        // on a circle of radius 120 centred on (100, 100) lies at
        // (100 − t, 0) where `sqrt(t² + 100²) = 120 ⇒ t ≈ 66.33`.
        // So clipped_last ≈ (33.67, 0) and the chord toward
        // original_last (100, 100) has direction ≈ (66.33, 100),
        // unit ≈ (0.553, 0.833) — non-trivial y component.
        let g = horizontal_line_with(|b| {
            b.set("x", Raw(vec![0.0_f64, 1.0, 1.0]))
                .set("y", Raw(vec![1.0_f64, 1.0, 0.0]))
                .set("end_marker", "arrow-closed")
                .set("end_marker_size", 10.0_f64)
                .set("clip_end_radius", 80.0_f64);
        });
        let scene = draw_into(&g);
        let xforms = fills_after_stroke(&scene);
        assert!(!xforms.is_empty(), "end marker emitted");
        let xf = xforms[0];
        let anchor = xf * Point::new(-1.0, 0.0);
        let tip = xf * Point::new(0.0, 0.0);
        let outward_x = tip.x - anchor.x;
        let outward_y = tip.y - anchor.y;
        let size_px = 10.0 * 96.0 / 72.0;

        // Expected unit chord toward the original last vertex in
        // panel coords (100, 100). Re-derive from the *actual*
        // recorded anchor so the test isn't fragile to primitive
        // precision in the trim calculation.
        let original_last = Point::new(100.0, 100.0);
        let clipped_last = anchor;
        let dx = original_last.x - clipped_last.x;
        let dy = original_last.y - clipped_last.y;
        let len = (dx * dx + dy * dy).sqrt();
        let exp_ox = dx / len * size_px;
        let exp_oy = dy / len * size_px;
        assert!(
            (outward_x - exp_ox).abs() < 1e-3,
            "outward.x mismatch: got {outward_x}, expected {exp_ox}"
        );
        assert!(
            (outward_y - exp_oy).abs() < 1e-3,
            "outward.y mismatch: got {outward_y}, expected {exp_oy}"
        );
        // Sanity: chord direction has a non-trivial y component. If
        // we'd used the local tangent along the first edge instead,
        // outward would be (±1, 0) and outward_y would be ~0.
        assert!(
            outward_y.abs() > 0.1 * size_px,
            "chord must carry a y component (was: {outward_y})"
        );
    }

    #[test]
    fn line_marker_respects_clip_start_radius() {
        // Horizontal line. `clip_start_radius = 15 pt` (user trim,
        // e.g. for a node boundary) + auto-clip `1.0 × 10 = 10 pt`
        // ⇒ effective trim 25 pt. The arrow anchor lands at
        // `25 pt_in_px`; the tip (chord direction, back along -x
        // toward the original first vertex) lands at the user clip
        // boundary, `15 pt_in_px`.
        let g = horizontal_line_with(|b| {
            b.set("start_marker", "arrow-closed")
                .set("start_marker_size", 10.0_f64)
                .set("clip_start_radius", 15.0_f64);
        });
        let scene = draw_into(&g);
        let xf = fills_before_stroke(&scene)[0];
        let anchor = xf * Point::new(-1.0, 0.0);
        let user_clip_px = 15.0 * 96.0 / 72.0;
        let auto_clip_px = 10.0 * 96.0 / 72.0;
        let expected_anchor_x = user_clip_px + auto_clip_px;
        assert!((anchor.x - expected_anchor_x).abs() < 1e-6);
    }

    #[test]
    fn line_marker_invert_flips_rotation() {
        let g = horizontal_line_with(|b| {
            b.set("end_marker", "arrow-closed")
                .set("end_marker_size", 10.0_f64)
                .set("end_marker_invert", true);
        });
        let scene = draw_into(&g);
        let xf = fills_after_stroke(&scene)[0];
        let tip = xf * Point::new(0.0, 0.0);
        let size_px = 10.0 * 96.0 / 72.0;
        assert!(
            (tip.x - (100.0 - size_px)).abs() < 1e-6,
            "tip.x = {} (expected {})",
            tip.x,
            100.0 - size_px
        );
    }

    #[test]
    fn line_marker_unknown_name_is_silent_no_op() {
        let g = horizontal_line_with(|b| {
            b.set("end_marker", "no-such-shape");
        });
        let scene = draw_into(&g);
        let fills = scene
            .ops
            .iter()
            .filter(|op| matches!(op, Op::Fill { .. }))
            .count();
        assert_eq!(fills, 0);
    }

    #[test]
    fn line_marker_fill_chain() {
        let blue = Color::new([0.0, 0.0, 1.0, 1.0]);
        let green = Color::new([0.0, 1.0, 0.0, 1.0]);

        // No fill, no end_marker_fill → marker uses stroke (red).
        let g = horizontal_line_with(|b| {
            b.set("end_marker", "arrow-closed");
        });
        let scene = draw_into(&g);
        let c = scene
            .ops
            .iter()
            .find_map(|op| match op {
                Op::Fill {
                    brush: crate::brush::Brush::Solid(c),
                    ..
                } => Some(*c),
                _ => None,
            })
            .unwrap();
        assert_eq!(c, red_solid());

        // fill=blue → marker uses blue.
        let g = horizontal_line_with(|b| {
            b.set("end_marker", "arrow-closed").set("fill", blue);
        });
        let scene = draw_into(&g);
        let c = scene
            .ops
            .iter()
            .find_map(|op| match op {
                Op::Fill {
                    brush: crate::brush::Brush::Solid(c),
                    ..
                } => Some(*c),
                _ => None,
            })
            .unwrap();
        assert_eq!(c, blue);

        // end_marker_fill=green overrides fill for the end marker.
        let g = horizontal_line_with(|b| {
            b.set("end_marker", "arrow-closed")
                .set("fill", blue)
                .set("end_marker_fill", green);
        });
        let scene = draw_into(&g);
        let c = scene
            .ops
            .iter()
            .find_map(|op| match op {
                Op::Fill {
                    brush: crate::brush::Brush::Solid(c),
                    ..
                } => Some(*c),
                _ => None,
            })
            .unwrap();
        assert_eq!(c, green);
    }

    #[test]
    fn clip_radii_too_large_skip_the_line() {
        // Polyline spans only 100 px; clip radii together exceed it →
        // no segments emitted.
        let mut g = LineGeom::builder()
            .set("x", Raw(vec![0.0_f64, 1.0]))
            .set("y", Raw(vec![0.5_f64, 0.5]))
            .set("stroke", red_solid())
            .set("clip_start_radius", 100.0_f64)
            .set("clip_end_radius", 100.0_f64)
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        let strokes = scene
            .ops
            .iter()
            .filter(|op| matches!(op, Op::Stroke { .. }))
            .count();
        assert_eq!(strokes, 0);
    }

    // ─── Ribbon-mode dispatch tests ─────────────────────────────────────

    fn mesh_ops(scene: &RecordingScene) -> Vec<&crate::mesh::Mesh> {
        scene
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::DrawMesh { mesh, .. } => Some(mesh),
                _ => None,
            })
            .collect()
    }

    fn stroke_count(scene: &RecordingScene) -> usize {
        scene
            .ops
            .iter()
            .filter(|op| matches!(op, Op::Stroke { .. }))
            .count()
    }

    #[test]
    fn constant_linewidth_stays_on_stroke_path() {
        // No within-mark variance → no upgrade.
        let mut g = LineGeom::builder()
            .keys(vec!["A", "A", "A"])
            .set("x", Raw(vec![0.0_f64, 0.5, 1.0]))
            .set("y", Raw(vec![0.5_f64, 0.5, 0.5]))
            .set("stroke", red_solid())
            .set("linewidth", 2.0_f64)
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        assert_eq!(stroke_count(&scene), 1);
        assert!(mesh_ops(&scene).is_empty());
    }

    #[test]
    fn varying_stroke_upgrades_to_mesh() {
        // Per-row stroke variation → ribbon upgrade.
        let red = Color::new([1.0, 0.0, 0.0, 1.0]);
        let blue = Color::new([0.0, 0.0, 1.0, 1.0]);
        let mut g = LineGeom::builder()
            .keys(vec!["A", "A", "A"])
            .set("x", Raw(vec![0.0_f64, 0.5, 1.0]))
            .set("y", Raw(vec![0.5_f64, 0.5, 0.5]))
            .set("stroke", vec![red, blue, red])
            .set("linewidth", 2.0_f64)
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        assert_eq!(stroke_count(&scene), 0);
        let meshes = mesh_ops(&scene);
        assert_eq!(meshes.len(), 1);
        // Colors array on the mesh should reflect per-vertex stroke
        // (red, blue, red roughly — quad-pair tessellation duplicates).
        assert!(meshes[0]
            .colors
            .iter()
            .any(|c| (c.components[2] - 1.0).abs() < 1e-3));
    }

    #[test]
    fn dashed_linetype_upgrades_to_per_dash_meshes() {
        // linetype != solid with varying linewidth → one ribbon mesh
        // per dash, no uniform stroke.
        let mut g = LineGeom::builder()
            .keys(vec!["A", "A", "A"])
            .set("x", Raw(vec![0.0_f64, 0.5, 1.0]))
            .set("y", Raw(vec![0.5_f64, 0.5, 0.5]))
            .set("stroke", red_solid())
            .set("linewidth", vec![2.0_f64, 6.0, 2.0])
            .set("linetype", Value::Linetype(linetype::dashed()))
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        assert_eq!(stroke_count(&scene), 0);
        let dashes = mesh_ops(&scene).len();
        assert!(
            dashes >= 2,
            "a dashed walk emits several meshes, got {dashes}"
        );
    }

    #[test]
    fn dashed_variable_width_lengthens_dashes_where_the_line_is_thick() {
        // Pattern steps are multiples of the local width: the same
        // `Dash(6)` spans ~8px on a uniformly thin line, but reaches
        // far further once it extends into a thick region.
        let shapes = registry();
        // A varying channel is required to stay on the ribbon path, so
        // the uniform case varies stroke colour instead of width.
        let first_dash_span = |linewidth: Vec<f64>, stroke: Channel| {
            let mut g = LineGeom::builder()
                .keys(vec!["A", "A", "A"])
                .set("x", Raw(vec![0.0_f64, 0.5, 1.0]))
                .set("y", Raw(vec![0.5_f64, 0.5, 0.5]))
                .set("stroke", stroke)
                .set("linewidth", linewidth)
                .set("linetype", Value::Linetype(linetype::dashed()))
                .build();
            g.rebuild_diff_against_previous();
            let scales = no_scales();
            let mut scene = RecordingScene::default();
            g.draw(
                &mut scene,
                &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
            );
            let m = mesh_ops(&scene);
            let min = m[0]
                .vertices
                .iter()
                .map(|v| v.x)
                .fold(f64::INFINITY, f64::min);
            let max = m[0]
                .vertices
                .iter()
                .map(|v| v.x)
                .fold(f64::NEG_INFINITY, f64::max);
            max - min
        };
        let gradient = vec![
            Color::new([1.0, 0.0, 0.0, 1.0]),
            Color::new([0.0, 0.0, 1.0, 1.0]),
            Color::new([1.0, 0.0, 0.0, 1.0]),
        ];
        let uniform = first_dash_span(vec![1.0_f64, 1.0, 1.0], gradient.clone().into());
        let tapering = first_dash_span(vec![1.0_f64, 20.0, 1.0], red_solid().into());
        assert!(
            tapering > uniform * 1.5,
            "a dash reaching into the thick region lengthens: uniform {uniform}, tapering {tapering}"
        );
    }

    #[test]
    fn dashed_variable_stroke_colour_interpolates_at_dash_cuts() {
        // A blue→red gradient under a dashed linetype: the first dash's
        // first vertex is blue, the last dash's last vertex is red —
        // cut points carry the interpolated colour, not one flat value.
        let mut g = LineGeom::builder()
            .keys(vec!["A", "A", "A"])
            .set("x", Raw(vec![0.0_f64, 0.5, 1.0]))
            .set("y", Raw(vec![0.5_f64, 0.5, 0.5]))
            .set(
                "stroke",
                vec![
                    Color::new([0.0, 0.0, 1.0, 1.0]),
                    Color::new([1.0, 0.0, 0.0, 1.0]),
                    Color::new([0.0, 0.0, 1.0, 1.0]),
                ],
            )
            .set("linewidth", 2.0_f64)
            .set("linetype", Value::Linetype(linetype::dashed()))
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        let meshes = mesh_ops(&scene);
        assert!(meshes.len() >= 2);
        let first_head = meshes.first().unwrap().colors[0].components;
        let mid = &meshes[meshes.len() / 2];
        let mid_c = mid.colors[mid.colors.len() / 2].components;
        assert!(first_head[2] > first_head[0], "head dash is blue-ish");
        assert!(
            mid_c[0] > first_head[0],
            "later dash picks up red: head {first_head:?}, mid {mid_c:?}"
        );
    }

    #[test]
    fn dashed_pinch_point_does_not_stall_the_walk() {
        // Width pinches to zero mid-line: the pattern ruler clamps to a
        // floor and dashes continue past the invisible region.
        let mut g = LineGeom::builder()
            .keys(vec!["A", "A", "A"])
            .set("x", Raw(vec![0.0_f64, 0.5, 1.0]))
            .set("y", Raw(vec![0.5_f64, 0.5, 0.5]))
            .set("stroke", red_solid())
            .set("linewidth", vec![4.0_f64, 0.0, 4.0])
            .set("linetype", Value::Linetype(linetype::dashed()))
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        assert!(mesh_ops(&scene).len() >= 2, "dashes span the pinch");
    }

    #[test]
    fn dashed_marker_pattern_sizes_markers_from_the_local_width() {
        // A marker step in the pattern stamps at the local line width:
        // with the width ramping up, the last marker's shape is scaled
        // larger than the first's.
        let mut g = LineGeom::builder()
            .keys(vec!["A", "A", "A"])
            .set("x", Raw(vec![0.0_f64, 0.5, 1.0]))
            .set("y", Raw(vec![0.5_f64, 0.5, 0.5]))
            .set("stroke", red_solid())
            .set("linewidth", vec![1.0_f64, 8.0, 16.0])
            .set(
                "linetype",
                Value::Linetype(linetype::pattern([
                    linetype::marker("circle"),
                    linetype::gap(6.0),
                ])),
            )
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        // Markers are fills; the scale lives in their transform.
        let fills: Vec<f64> = scene
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Fill { transform, .. } => Some(transform.determinant().abs().sqrt()),
                _ => None,
            })
            .collect();
        assert!(fills.len() >= 2, "several marker stamps, got {fills:?}");
        let first = fills[0];
        let last = *fills.last().unwrap();
        assert!(
            last > first * 2.0,
            "marker scale follows the ramping width: first {first}, last {last}"
        );
    }

    #[test]
    fn corner_radius_blocks_upgrade() {
        // corner_radius > 0 → stay on kurbo path even with variance.
        let mut g = LineGeom::builder()
            .keys(vec!["A", "A", "A"])
            .set("x", Raw(vec![0.0_f64, 0.5, 1.0]))
            .set("y", Raw(vec![0.5_f64, 0.5, 0.5]))
            .set("stroke", red_solid())
            .set("linewidth", vec![2.0_f64, 6.0, 2.0])
            .set("corner_radius", 2.0_f64)
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        assert_eq!(stroke_count(&scene), 1);
        assert!(mesh_ops(&scene).is_empty());
    }

    #[test]
    fn zero_linewidth_at_first_row_still_renders_ribbon() {
        // A `linewidth` range starting at 0 puts a zero on the mark's
        // first row. The rest of the mark is wide, so the ribbon
        // renders with a pinch at the start rather than vanishing.
        let mut g = LineGeom::builder()
            .keys(vec!["A", "A", "A"])
            .set("x", Raw(vec![0.0_f64, 0.5, 1.0]))
            .set("y", Raw(vec![0.5_f64, 0.5, 0.5]))
            .set("stroke", red_solid())
            .set("linewidth", vec![0.0_f64, 15.0, 30.0])
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        assert_eq!(stroke_count(&scene), 0);
        let meshes = mesh_ops(&scene);
        assert_eq!(meshes.len(), 1);
        // The zero-width end pinches to the centreline (y = 50) while
        // the wide end spans half of 30 pt = 20 px either side.
        let ys_at_start: Vec<f64> = meshes[0]
            .vertices
            .iter()
            .filter(|v| v.x < 1.0)
            .map(|v| v.y)
            .collect();
        assert!(
            ys_at_start.iter().all(|y| (y - 50.0).abs() < 1e-6),
            "expected pinched start shoulders at y = 50, got {ys_at_start:?}"
        );
        let max_y = meshes[0]
            .vertices
            .iter()
            .map(|v| v.y)
            .fold(f64::NEG_INFINITY, f64::max);
        assert!(
            (max_y - 70.0).abs() < 1e-6,
            "expected widest shoulder at y = 70, got {max_y}"
        );
    }

    #[test]
    fn all_zero_linewidth_draws_nothing() {
        // No within-mark variance and a non-positive width → nothing to
        // stroke, and no ribbon upgrade to reinterpret it.
        let mut g = LineGeom::builder()
            .keys(vec!["A", "A", "A"])
            .set("x", Raw(vec![0.0_f64, 0.5, 1.0]))
            .set("y", Raw(vec![0.5_f64, 0.5, 0.5]))
            .set("stroke", red_solid())
            .set("linewidth", vec![0.0_f64, 0.0, 0.0])
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        assert_eq!(stroke_count(&scene), 0);
        assert!(mesh_ops(&scene).is_empty());
    }

    #[test]
    fn negative_linewidth_pinches_instead_of_flipping() {
        // A scale range reaching below zero clamps to a pinch — the
        // ribbon's shoulders never cross the centreline.
        let mut g = LineGeom::builder()
            .keys(vec!["A", "A"])
            .set("x", Raw(vec![0.0_f64, 1.0]))
            .set("y", Raw(vec![0.5_f64, 0.5]))
            .set("stroke", red_solid())
            .set("linewidth", vec![-10.0_f64, 30.0])
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        let meshes = mesh_ops(&scene);
        assert_eq!(meshes.len(), 1);
        let ys_at_start: Vec<f64> = meshes[0]
            .vertices
            .iter()
            .filter(|v| v.x < 1.0)
            .map(|v| v.y)
            .collect();
        assert!(
            ys_at_start.iter().all(|y| (y - 50.0).abs() < 1e-6),
            "expected clamped start shoulders at y = 50, got {ys_at_start:?}"
        );
    }

    #[test]
    fn ribbon_with_end_clip_produces_clipped_mesh() {
        // Variance + clip_end_radius > 0 → upgrade, clip the triple in
        // attrs-aware mode. The terminal mesh half-width should fall
        // between the two adjacent data half-widths because the synth
        // endpoint is lerped on the segment.
        let mut g = LineGeom::builder()
            .keys(vec!["A", "A"])
            .set("x", Raw(vec![0.0_f64, 1.0]))
            .set("y", Raw(vec![0.5_f64, 0.5]))
            .set("stroke", red_solid())
            // 2 pt → 12 pt in px = (1.33, 8.0); half-widths 0.667, 4.0
            .set("linewidth", vec![2.0_f64, 12.0])
            .set("clip_end_radius", 18.0_f64)
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        assert_eq!(stroke_count(&scene), 0);
        let meshes = mesh_ops(&scene);
        assert_eq!(meshes.len(), 1);
        // Ribbon mesh has ≥ 4 vertices (2 data points × 2 sides). The
        // clip produced a new endpoint between rows 0 and 1, so the
        // mesh's last x coordinate is < 100 px (the unclipped endpoint).
        let max_x = meshes[0]
            .vertices
            .iter()
            .map(|v| v.x)
            .fold(f64::NEG_INFINITY, f64::max);
        assert!(
            max_x < 100.0,
            "expected clipped endpoint < 100 px, got max_x = {max_x}"
        );
    }

    // ── Vertex markers ──

    /// Count fill ops in the scene — one per stamped "circle" marker.
    fn fill_count(scene: &RecordingScene) -> usize {
        scene
            .ops
            .iter()
            .filter(|op| matches!(op, Op::Fill { .. }))
            .count()
    }

    #[test]
    fn vertex_marker_stamps_once_per_vertex() {
        let mut g = LineGeom::builder()
            .set("x", vec![0.0_f64, 0.5, 1.0])
            .set("y", vec![0.0_f64, 1.0, 0.0])
            .set("stroke", red_solid())
            .set("vertex_marker", "circle")
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        assert_eq!(fill_count(&scene), 3, "one stamp per vertex");
    }

    #[test]
    fn vertex_marker_per_row_size_and_fill_respected() {
        // Data-mapped size / fill: the two stamps scale and colour
        // independently.
        let mut g = LineGeom::builder()
            .set("x", vec![0.0_f64, 1.0])
            .set("y", vec![0.0_f64, 0.0])
            .set("stroke", red_solid())
            .set("vertex_marker", vec!["circle", "circle"])
            .set("vertex_marker_size", vec![3.0_f64, 9.0])
            .set(
                "vertex_marker_fill",
                vec![
                    Color::new([0.0, 0.0, 0.0, 1.0]),
                    Color::new([1.0, 1.0, 1.0, 1.0]),
                ],
            )
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        let fills: Vec<(f64, &crate::brush::Brush)> = scene
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Fill {
                    transform, brush, ..
                } => Some((transform.as_coeffs()[0].abs(), brush)),
                _ => None,
            })
            .collect();
        assert_eq!(fills.len(), 2);
        // The 9pt stamp's scale is 3× the 3pt stamp's.
        assert!(
            (fills[1].0 / fills[0].0 - 3.0).abs() < 1e-9,
            "scale ratio {}",
            fills[1].0 / fills[0].0
        );
    }

    #[test]
    fn vertex_marker_stamps_at_gap_adjacent_terminals() {
        // The middle row is missing, splitting the line into two
        // 2-vertex runs. All four finite vertices stamp — the
        // gap-adjacent run terminals too.
        let mut g = LineGeom::builder()
            .set("x", vec![0.0_f64, 0.25, f64::NAN, 0.75, 1.0])
            .set("y", vec![0.0_f64, 0.0, 0.0, 0.0, 0.0])
            .set("stroke", red_solid())
            .set("vertex_marker", "circle")
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        assert_eq!(fill_count(&scene), 4, "only finite vertices stamp");
    }

    #[test]
    fn vertex_marker_buffer_trims_the_stroke() {
        // A buffered middle vertex splits one stroke into two sub-runs.
        let mut g = LineGeom::builder()
            .set("x", vec![0.0_f64, 0.5, 1.0])
            .set("y", vec![0.0_f64, 0.0, 0.0])
            .set("stroke", red_solid())
            .set("vertex_marker_buffer", 9.0_f64)
            .set("vertex_marker", "circle")
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        // Two stroked sub-runs + one marker-outline stroke per stamp
        // (3 stamps × 1) — but the stamps' strokes are scaled
        // transforms; count only body strokes by path length instead:
        // two sub-runs means two body stroke ops with identity xform.
        let body_strokes = scene
            .ops
            .iter()
            .filter(
                |op| matches!(op, Op::Stroke { transform, .. } if *transform == Affine::IDENTITY),
            )
            .count();
        assert_eq!(body_strokes, 2, "buffer splits the stroke in two");
    }

    #[test]
    fn vertex_marker_auto_buffer_trims_by_marker_extent() {
        // No explicit buffer: a set marker trims the stroke by the
        // shape's own forward extent — the same auto-clip endpoint
        // markers get. A 12 pt circle on a 100 px line must visibly
        // shorten the stroke.
        let mut g = LineGeom::builder()
            .set("x", vec![0.0_f64, 1.0])
            .set("y", vec![0.0_f64, 0.0])
            .set("stroke", red_solid())
            .set("vertex_marker", "circle")
            .set("vertex_marker_size", 12.0_f64)
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        let body_strokes = scene
            .ops
            .iter()
            .filter(
                |op| matches!(op, Op::Stroke { transform, .. } if *transform == Affine::IDENTITY),
            )
            .count();
        // Both endpoints are buffered (the circle's auto extent at
        // each end), but the two trims on a two-vertex line leave a
        // single middle sub-run — one body stroke, and it must be
        // shorter than the untrimmed 100 px.
        assert_eq!(body_strokes, 1);
    }

    #[test]
    fn vertex_marker_ribbon_mode_sizes_stamps_at_local_width() {
        // Varying linewidth upgrades to ribbon mode; the marker size
        // default (3 × linewidth) follows the local width.
        let mut g = LineGeom::builder()
            .keys(vec!["A", "A"])
            .set("x", vec![0.0_f64, 1.0])
            .set("y", vec![0.0_f64, 0.0])
            .set("linewidth", vec![2.0_f64, 8.0])
            .set("stroke", red_solid())
            .set("vertex_marker", "circle")
            .set("vertex_marker_buffer", 0.0_f64)
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        let scales_seen: Vec<f64> = scene
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Fill { transform, .. } => Some(transform.as_coeffs()[0].abs()),
                _ => None,
            })
            .collect();
        assert_eq!(scales_seen.len(), 2);
        // 3× local width: 6 pt vs 24 pt → scale ratio 4.
        let ratio = scales_seen[1] / scales_seen[0];
        assert!((ratio - 4.0).abs() < 1e-9, "scale ratio {ratio}");
    }

    #[test]
    fn vertex_marker_stroke_defaults_to_line_stroke_and_overrides() {
        // Marker outline colours: the first line binds no
        // `vertex_marker_stroke` (rings take the line's red), the
        // second maps it to blue.
        let marker_brushes = |g: &mut LineGeom| -> Vec<Color> {
            g.rebuild_diff_against_previous();
            let shapes = registry();
            let scales = no_scales();
            let mut scene = RecordingScene::default();
            g.draw(
                &mut scene,
                &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
            );
            scene
                .ops
                .iter()
                .filter_map(|op| match op {
                    // Marker-outline strokes carry the stamp's scale
                    // transform; the body stroke is identity.
                    Op::Stroke {
                        transform,
                        brush: crate::brush::Brush::Solid(c),
                        ..
                    } if *transform != Affine::IDENTITY => Some(*c),
                    _ => None,
                })
                .collect()
        };

        let mut default = LineGeom::builder()
            .set("x", vec![0.0_f64, 1.0])
            .set("y", vec![0.0_f64, 0.0])
            .set("stroke", red_solid())
            .set("vertex_marker", "circle")
            .build();
        assert!(
            marker_brushes(&mut default)
                .iter()
                .all(|c| *c == red_solid()),
            "unset vertex_marker_stroke follows the line stroke"
        );

        let blue = Color::new([0.0, 0.0, 1.0, 1.0]);
        let mut mapped = LineGeom::builder()
            .set("x", vec![0.0_f64, 1.0])
            .set("y", vec![0.0_f64, 0.0])
            .set("stroke", red_solid())
            .set("vertex_marker", "circle")
            .set("vertex_marker_stroke", blue)
            .build();
        assert!(
            marker_brushes(&mut mapped).iter().all(|c| *c == blue),
            "bound vertex_marker_stroke overrides the line stroke"
        );
    }

    #[test]
    fn vertex_marker_stamps_inside_mark_transform() {
        // A rotated mark stamps its vertex markers under the same
        // non-identity transform as the stroke.
        use std::f64::consts::PI;
        let mut g = LineGeom::builder()
            .set("x", vec![0.0_f64, 1.0])
            .set("y", vec![0.0_f64, 0.0])
            .set("stroke", red_solid())
            .set("angle", PI)
            .set("vertex_marker", "circle")
            .build();
        g.rebuild_diff_against_previous();
        let shapes = registry();
        let scales = no_scales();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 100.0, 100.0), &shapes, &scales),
        );
        let stamp_xforms: Vec<Affine> = scene
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Fill { transform, .. } => Some(*transform),
                _ => None,
            })
            .collect();
        assert_eq!(stamp_xforms.len(), 2);
        for x in stamp_xforms {
            assert!(
                x.as_coeffs()[0] < 0.0,
                "π rotation should flip the stamp's x basis"
            );
        }
    }
}
