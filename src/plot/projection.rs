//! Coordinate projection — converts per-channel panel-fractions into
//! pixel positions inside the panel rect.
//!
//! Ships [`Projection::Cartesian`] (default rectilinear),
//! [`Projection::Polar`] (with configurable angular range — see
//! [`PolarProjection`]), [`Projection::Custom`] (drawing surface
//! shaped by an arbitrary set of polygons + user-supplied graticules —
//! see [`CustomProjection`]), and [`Projection::Ternary`] (three
//! barycentric channels on an inscribed triangle — see
//! [`TernaryProjection`]). The signature is N-channel
//! (`project_to_panel_px(panel, &[f64])`) so projections consuming
//! more than two channels (Ternary's three weights) drop in without
//! changing the projection call — though a geom still has to *supply*
//! a third channel, which is why the ternary-aware geoms declare an
//! optional `"z"` channel.
//!
//! ## Why this exists
//!
//! Before this module, every geom did the panel-rect conversion inline:
//!
//! ```ignore
//! let px = panel.x0 + x_frac * (panel.x1 - panel.x0);
//! let py = panel.y1 - y_frac * (panel.y1 - panel.y0);  // y flips
//! ```
//!
//! That math is **Cartesian-specific**. A polar projection needs to map
//! `(theta_frac, r_frac)` onto a centred inscribed disk; ternary needs
//! `(a, b, c)` → barycentric coords on a triangle. By routing through a
//! projection method, the geom's hot loop stays the same shape and the
//! coordinate math lives in one place per projection.
//!
//! For Cartesian the projection collapses to exactly the inlined math
//! above — the match arm is monomorphic and the compiler optimises it
//! back to a direct multiply. Polar runs the polar math; under polar
//! `is_linear() == false` so connected geoms densify their edges via
//! [`Projection::interpolate_segment`].
//!
//! ## Spatial projection is one instance of a broader pattern
//!
//! `Projection` is the *spatial* case of a more general **scale
//! combiner**: scale-map several channels independently, then combine
//! the scaled values into a single higher-level aesthetic. The same
//! pattern applies to other aesthetics:
//!
//! | Combiner            | Channels (typical) | Output       |
//! |---------------------|--------------------|--------------|
//! | Position (this file) | `x`, `y` (Cartesian); `theta`, `radius` (Polar); `a`, `b`, `c` (Ternary) | `(px, py)` |
//! | Color (future)       | `hue`, `lightness`, `saturation`; or `r`, `g`, `b`; or `color` + `alpha` | `Color` |
//! | Size (future)        | `width`, `height`; or uniform `size` | `f64` or `(w, h)` |
//! | Stroke spec (future) | `linewidth`, `cap`, `join`, `linetype`     | `Stroke` |
//!
//! Hephaestus already has a degenerate two-channel color combiner
//! hard-wired into every geom that supports `fill_opacity`:
//! `resolve_color_channel(fill, …) + override_alpha(color, opacity)`
//! is exactly `(Color, alpha: f64) → Color`. A future `ColorProjection`
//! would make that user-configurable — bind `hue` to one scale,
//! `lightness` to another, `alpha` to a third, and the projection
//! combines them.
//!
//! **Why these live as separate concrete types instead of one generic
//! `Combiner<I, O>` trait:**
//!
//! - Output types differ (`(f64, f64)`, `Color`, `f64`, `Stroke`, …).
//!   A generic trait would force per-row dynamic dispatch or
//!   monomorphisation across geom code paths.
//! - The "is the mapping linear and does it need densification?"
//!   question only applies to *spatial* output — colors and sizes
//!   have no connectivity to densify between.
//! - The hot-loop integration into geoms is different per output kind
//!   (position threads through `project_to_panel_px`; color would
//!   replace `resolve_color_channel`; etc.).
//!
//! When non-spatial combiners land, they live in sibling modules
//! (`color_projection.rs`, `size_projection.rs`, …) with their own
//! enums and their own integration into the per-row resolution helpers.
//! What's shared is the **design pattern**, not a trait:
//!
//! - Channel-name declaration (`consume_channels() -> &[&str]`).
//! - Enum-tag + match dispatch (no `Arc<dyn>`), matching the
//!   [`scales`](crate::scales) crate's style.
//! - User-facing binding (`plot.bind("hue", "category_scale")`).
//!
//! The `is_linear` / `interpolate_segment` methods on this enum are
//! **spatial-only concerns** (geodesic-vs-chord rendering of connected
//! shapes). Future color / size / stroke combiners won't have them.

use crate::geometry::{Point, Rect};
use crate::scales::geometry::{Coord, Polygon as GeoPolygon};

/// Where this projection wants its axis chrome drawn. Cartesian uses
/// the standard patch axis slots (`AxisLeft`, `AxisBottom`, etc.).
/// Polar / Custom / Ternary draw their chrome inside the panel
/// rect because there's no rectilinear edge to align to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChromeStrategy {
    /// Use the patch's anatomical axis slots. The standard rectilinear
    /// layout.
    PatchSlots,
    /// Draw axes inside the panel rect; leave the axis slots empty.
    /// Used by Polar (concentric arcs + radial spokes), Custom
    /// (graticules only) and Ternary (triangle outline + per-channel
    /// grid lines).
    ///
    /// **Known limitation:** tick / break *labels* may extend outside
    /// the panel rect (e.g. polar theta labels sit just beyond the
    /// outermost circle). Today they're drawn unclipped into whatever
    /// space the panel has around the inscribed bbox. The proper fix
    /// — populate the four axis slots with polar-specific bleed
    /// `Measure`s so the layout solver reserves space, then bleed
    /// labels into those strips — is a follow-up. The bleed amount
    /// is exactly calculable from the max label dimension projected
    /// along each cardinal direction (partial-arc configurations
    /// only contribute on the sides covered by active spokes).
    InsidePanel,
}

/// Coordinate projection.
///
/// The N-channel `project_to_panel_px(panel, &[f64])` signature is
/// designed so future variants that consume more than two channels
/// (Ternary's three barycentric coords) can drop in without changing
/// the geom call sites.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Projection {
    /// Identity over `(x, y)`. The fraction-to-pixel map is the
    /// canonical `panel.x0 + x_frac * panel_w`, `panel.y1 - y_frac *
    /// panel_h` (y flips so positive y maps "up" visually).
    #[default]
    Cartesian,
    /// Polar coordinates with a configurable angular range. Reads two
    /// channels — one for theta, one for radius — and projects them
    /// onto a centred inscribed disk (or an annular ring when the
    /// projection has an inner radius). Supports partial-arc layouts
    /// (gauges, half-disks). See [`PolarProjection`].
    Polar(PolarProjection),
    /// Custom drawing surface defined by an arbitrary set of polygons
    /// in data space, plus user-supplied graticule polylines as overlay
    /// grid lines. Coordinate math is identical to Cartesian — the
    /// outline shapes the panel surface and the clip, it does not warp
    /// coordinates. See [`CustomProjection`].
    Custom(CustomProjection),
    /// Ternary (barycentric) coordinates: three channel fractions
    /// normalised to weights on an inscribed equilateral triangle.
    /// Linear under [`Projection::is_linear`] — no edge densification.
    /// See [`TernaryProjection`].
    Ternary(TernaryProjection),
}

/// How edges between data points are interpreted under a polar
/// projection. The point-to-pixel math is identical either way; the
/// difference is whether connecting lines follow the projected arc
/// (geodesic) or are straight pixel-space chords between consecutive
/// theta-break positions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PolarEdgeStyle {
    /// Edges follow the projected polar geodesic — arcs for theta
    /// variation, straight radial lines for radius variation. The
    /// natural interpretation for continuous theta domains (time
    /// series in polar coords, scatter plots, polar histograms).
    /// Densification is chord-error driven (see
    /// [`Projection::interpolate_segment`]).
    #[default]
    Geodesic,
    /// Edges are straight pixel-space chords between consecutive
    /// theta-break positions — the classic radar / spider chart look.
    /// The categories live at the [`PolarProjection::theta_break_fracs`]
    /// positions; a polyline crossing K breaks bends K times, with
    /// each bend at the radius linearly interpolated from the
    /// surrounding data vertices. A ring's closing edge counts its
    /// crossings across the seam on a full-turn sweep — see
    /// [`Projection::interpolate_closing_segment`].
    ///
    /// `is_linear()` is still **false** under `Chord` — a polyline
    /// crossing one or more breaks isn't a straight line in panel
    /// space. The difference from `Geodesic` is that interior samples
    /// land at the **break crossings** rather than at chord-error-driven
    /// arc-length intervals.
    ///
    /// Chrome adjustments under `Chord`:
    /// - Concentric "rings" become polygons connecting the theta
    ///   scale's break positions at each radius break — the classic
    ///   radar grid look.
    /// - Side caps (for partial-arc configurations) are skipped —
    ///   the outermost polygon ring already closes the figure.
    Chord,
}

/// Configurable polar projection. Maps two channel-space fractions
/// onto a centred inscribed disk inside the panel rect:
///
/// - **Channels** ([`Self::channels`], default `"x"` / `"y"`) — which
///   channel drives theta and which drives radius. Theta frac 0 maps
///   to the sweep start, frac 1 to the sweep end; radius frac 0 maps
///   to the inner radius, frac 1 to the outer radius.
/// - **Sweep** ([`Self::theta_range`]) — angular span in radians, math
///   convention (0 = 3 o'clock, π/2 = 12 o'clock). Span sign sets
///   sweep direction: `end - start < 0` is clockwise, `> 0` is
///   counter-clockwise.
/// - **Radii** ([`Self::inner_radius`] / [`Self::outer_radius`]) — the
///   hole at the centre and the cap on the outer edge, both as
///   fractions. A zero inner radius is a filled disk; a positive one
///   is a ring (donut, gauge).
/// - **Edge style** ([`Self::edges`]) — [`PolarEdgeStyle::Geodesic`]
///   (default; arcs between data points) or [`PolarEdgeStyle::Chord`]
///   (straight chords — the radar / spider chart look).
///
/// Constructed via [`Projection::polar`] (full clockwise circle from
/// 12 o'clock), [`Projection::gauge`] (half-disk arc with a hole),
/// or [`Projection::radar`] (full circle with chord-style edges and
/// polygon grid), then refined with the chainable builders:
///
/// ```
/// use hephaestus::plot::projection::PolarProjection;
///
/// let quarter = PolarProjection::full_circle()
///     .theta_range(0.0, std::f64::consts::FRAC_PI_2)
///     .inner_radius(0.3);
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct PolarProjection {
    /// Channel name read as theta.
    angle_channel: String,
    /// Channel name read as radius.
    radius_channel: String,
    /// Angle at `theta_frac = 0`, in radians (math convention).
    theta_start: f64,
    /// Angle at `theta_frac = 1`, in radians (math convention).
    theta_end: f64,
    /// Inner radius as a fraction of the outer radius, in `[0, 1)`.
    inner_radius_frac: f64,
    /// How edges between data points are interpreted.
    edge_style: PolarEdgeStyle,
    /// Theta-break positions, sorted ascending.
    theta_break_fracs: Vec<f64>,
    /// Size + offset the disk from the projected bbox rather than the
    /// panel's geometric centre.
    fit_to_bbox: bool,
    /// Outer radius as a fraction of the natural maximum, in `[0, 1]`.
    outer_radius_frac: f64,
}

/// Largest inner-radius fraction [`PolarProjection::inner_radius`]
/// accepts — the hole has to stay strictly inside the outer edge, so
/// the bound is the largest `f64` below one.
const MAX_INNER_RADIUS_FRAC: f64 = 1.0 - f64::EPSILON;

impl PolarProjection {
    /// Full clockwise circle from 12 o'clock. Default for
    /// [`Projection::polar`].
    pub fn full_circle() -> Self {
        PolarProjection {
            angle_channel: "x".into(),
            radius_channel: "y".into(),
            theta_start: std::f64::consts::FRAC_PI_2,
            theta_end: std::f64::consts::FRAC_PI_2 - std::f64::consts::TAU,
            inner_radius_frac: 0.0,
            edge_style: PolarEdgeStyle::Geodesic,
            theta_break_fracs: Vec::new(),
            fit_to_bbox: true,
            outer_radius_frac: 1.0,
        }
    }

    /// Half-disk gauge: 9 o'clock → 12 o'clock → 3 o'clock, with a
    /// 40 %-of-radius hole at the centre. Default for
    /// [`Projection::gauge`].
    pub fn gauge() -> Self {
        PolarProjection {
            angle_channel: "x".into(),
            radius_channel: "y".into(),
            theta_start: std::f64::consts::PI,
            theta_end: 0.0,
            inner_radius_frac: 0.4,
            edge_style: PolarEdgeStyle::Geodesic,
            theta_break_fracs: Vec::new(),
            fit_to_bbox: true,
            outer_radius_frac: 1.0,
        }
    }

    /// Radar / spider chart with `n_categories` evenly-spaced
    /// vertices around a full CW circle from 12 o'clock. Edges
    /// between data points are chord-style; polylines that span
    /// multiple categories bend at each crossed category boundary.
    ///
    /// Sweep direction is **CW** (negative span) — matching
    /// [`PolarProjection::full_circle`] and the typical decoding
    /// direction a viewer reads angular position in (clockwise from
    /// 12 o'clock, like a clock face). Chain [`Self::theta_range`] for
    /// a CCW radar or partial-arc radar.
    ///
    /// The theta breaks are set to **band-centre** positions
    /// `(i + 0.5) / N` — these match what `Scale::map` returns for a
    /// discrete scale with `N` entries, so the natural pairing
    /// `scale::discrete([N category names])` + `Projection::radar(N)`
    /// aligns the polygon vertices, axis spokes, and data positions
    /// without further configuration.
    pub fn radar(n_categories: usize) -> Self {
        let n = n_categories.max(2);
        let theta_break_fracs: Vec<f64> = (0..n).map(|i| (i as f64 + 0.5) / n as f64).collect();
        PolarProjection {
            angle_channel: "x".into(),
            radius_channel: "y".into(),
            theta_start: std::f64::consts::FRAC_PI_2,
            theta_end: std::f64::consts::FRAC_PI_2 - std::f64::consts::TAU,
            inner_radius_frac: 0.0,
            edge_style: PolarEdgeStyle::Chord,
            theta_break_fracs,
            fit_to_bbox: true,
            outer_radius_frac: 1.0,
        }
    }

    /// Set the channel names read as theta and radius. Both are
    /// matched against the names a geom passes for its first and
    /// second spatial channel, so naming radius `"x"` puts the x
    /// channel on the radial axis.
    pub fn channels(mut self, angle: impl Into<String>, radius: impl Into<String>) -> Self {
        self.angle_channel = angle.into();
        self.radius_channel = radius.into();
        self
    }

    /// Set the angular sweep in radians, math convention (0 = 3
    /// o'clock, π/2 = 12 o'clock). Theta frac 0 lands on `start` and
    /// frac 1 on `end`, so `end < start` sweeps clockwise. Non-finite
    /// endpoints leave the sweep untouched.
    pub fn theta_range(mut self, start: f64, end: f64) -> Self {
        if start.is_finite() && end.is_finite() {
            self.theta_start = start;
            self.theta_end = end;
        }
        self
    }

    /// Set the hole at the centre as a fraction of the outer radius.
    /// `0.0` is a filled disk; anything larger opens a ring (donut,
    /// gauge). Clamped into `[0, 1)` so the hole always stays inside
    /// the outer edge; non-finite input resets to a filled disk.
    pub fn inner_radius(mut self, frac: f64) -> Self {
        self.inner_radius_frac = if frac.is_finite() {
            frac.clamp(0.0, MAX_INNER_RADIUS_FRAC)
        } else {
            0.0
        };
        self
    }

    /// Set the outer radius as a fraction of the projection's natural
    /// maximum — the inscribed-disk radius for a full circle, or the
    /// bbox-fitted radius for a partial arc under [`Self::fit_to_bbox`].
    /// `1.0` (the default) fills the available space. Clamped into
    /// `[0, 1]`; non-finite input resets to `1.0`.
    ///
    /// Pairs with [`Self::inner_radius`] for concentric nesting: an
    /// outer projection with `inner_radius(0.5)` and an inner one with
    /// `outer_radius(0.5)`, both with `fit_to_bbox(false)`, draw on
    /// disjoint annular regions of the same panel.
    pub fn outer_radius(mut self, frac: f64) -> Self {
        self.outer_radius_frac = if frac.is_finite() {
            frac.clamp(0.0, 1.0)
        } else {
            1.0
        };
        self
    }

    /// Set how edges between data points are interpreted — arcs along
    /// the projected geodesic, or straight chords bending at each
    /// theta break.
    pub fn edges(mut self, style: PolarEdgeStyle) -> Self {
        self.edge_style = style;
        self
    }

    /// Set the theta-break positions (channel-space fractions) used as
    /// polygon vertices under [`PolarEdgeStyle::Chord`]. Typically
    /// band centres `(i + 0.5) / N` for N evenly-spaced categories.
    ///
    /// The input is **sorted ascending** and non-finite entries are
    /// dropped: chrome polygon rings and
    /// [`Projection::interpolate_segment`] both walk the list in
    /// order, so an unsorted list would draw self-crossing rings.
    pub fn theta_breaks(mut self, fracs: impl IntoIterator<Item = f64>) -> Self {
        let mut fracs: Vec<f64> = fracs.into_iter().filter(|f| f.is_finite()).collect();
        fracs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        self.theta_break_fracs = fracs;
        self
    }

    /// Size and offset the inscribed disk from the projected bounding
    /// box rather than the panel's geometric centre. On by default, so
    /// partial-arc projections (gauges, half-disks) fill the panel with
    /// their swept area.
    ///
    /// Turn it off when two or more polar projections share one panel
    /// (concentric nesting, partial arcs at different sweep offsets) so
    /// they agree on a common centre and maximum radius.
    pub fn fit_to_bbox(mut self, fit: bool) -> Self {
        self.fit_to_bbox = fit;
        self
    }

    /// Channel name read as theta.
    pub fn angle_channel(&self) -> &str {
        &self.angle_channel
    }

    /// Channel name read as radius.
    pub fn radius_channel(&self) -> &str {
        &self.radius_channel
    }

    /// Angle at theta frac 0, in radians (math convention).
    pub fn theta_start(&self) -> f64 {
        self.theta_start
    }

    /// Angle at theta frac 1, in radians (math convention).
    pub fn theta_end(&self) -> f64 {
        self.theta_end
    }

    /// Hole at the centre as a fraction of the outer radius, in `[0, 1)`.
    pub fn inner_radius_frac(&self) -> f64 {
        self.inner_radius_frac
    }

    /// Outer radius as a fraction of the natural maximum, in `[0, 1]`.
    pub fn outer_radius_frac(&self) -> f64 {
        self.outer_radius_frac
    }

    /// How edges between data points are interpreted.
    pub fn edge_style(&self) -> PolarEdgeStyle {
        self.edge_style
    }

    /// Theta-break positions, sorted ascending. Empty unless breaks
    /// were configured.
    pub fn theta_break_fracs(&self) -> &[f64] {
        &self.theta_break_fracs
    }

    /// True when the disk is sized and offset from the projected
    /// bounding box rather than the panel's geometric centre.
    pub fn is_fit_to_bbox(&self) -> bool {
        self.fit_to_bbox
    }

    /// Bounding box in unit-radius math-convention coordinates — the
    /// rect that tightly encloses the swept area at full outer
    /// radius. Used to size and centre the projection inside the
    /// panel.
    ///
    /// For a full circle this is `(-1, -1, 1, 1)`. For a partial arc
    /// the bbox tracks just the swept region: a half-disk gauge
    /// (theta_start = π → theta_end = 0) returns `(-1, 0, 1, 1)`
    /// (no swept area in the bottom half).
    pub fn bounding_box_units(&self) -> (f64, f64, f64, f64) {
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_y = f64::NEG_INFINITY;

        let mut accumulate = |x: f64, y: f64| {
            min_x = min_x.min(x);
            max_x = max_x.max(x);
            min_y = min_y.min(y);
            max_y = max_y.max(y);
        };

        let use_polygon =
            matches!(self.edge_style, PolarEdgeStyle::Chord) && !self.theta_break_fracs.is_empty();

        if use_polygon {
            // Chord-style with explicit categories: the outer boundary
            // is the polygon connecting each category vertex on the
            // unit circle. Smaller than the inscribing arc, so we
            // size to the polygon's actual extent.
            for &frac in &self.theta_break_fracs {
                let theta = self.theta_for_frac(frac);
                accumulate(theta.cos(), theta.sin());
            }
            // Also include the endpoints if this is a partial-arc
            // radar — the user can draw between theta_start and the
            // first break, or the last break and theta_end.
            accumulate(self.theta_start.cos(), self.theta_start.sin());
            accumulate(self.theta_end.cos(), self.theta_end.sin());
        } else {
            // Outer endpoints.
            accumulate(self.theta_start.cos(), self.theta_start.sin());
            accumulate(self.theta_end.cos(), self.theta_end.sin());

            // Cardinal direction unit vectors reached by the sweep
            // contribute bbox extrema (the arc passes through them).
            // Check 0, ±π/2, ±π, ±3π/2 since the sweep can be up to ±TAU.
            for k in -2..=2 {
                let target = k as f64 * std::f64::consts::FRAC_PI_2;
                if angle_in_sweep(target, self.theta_start, self.theta_end) {
                    accumulate(target.cos(), target.sin());
                }
            }
        }

        if self.inner_radius_frac > 0.0 {
            let inner = self.inner_radius_frac;
            if use_polygon {
                // Inner polygon at the same theta_break_fracs.
                for &frac in &self.theta_break_fracs {
                    let theta = self.theta_for_frac(frac);
                    accumulate(inner * theta.cos(), inner * theta.sin());
                }
            } else {
                // Ring layout: include inner-arc endpoints. The inner
                // arc shares the same angular range; for cardinals it
                // lies INSIDE the outer arc's bbox so doesn't expand
                // it. Endpoints contribute when they project to bbox
                // extrema (typically for partial arcs).
                accumulate(
                    inner * self.theta_start.cos(),
                    inner * self.theta_start.sin(),
                );
                accumulate(inner * self.theta_end.cos(), inner * self.theta_end.sin());
            }
        } else {
            // Filled pie: the polar centre (0, 0) is part of the
            // swept area.
            accumulate(0.0, 0.0);
        }

        (min_x, min_y, max_x, max_y)
    }

    /// Geometry of the inscribed disk for this panel. Uses
    /// [`Self::bounding_box_units`] to scale and position the
    /// projection so partial-arc layouts don't waste the unused half
    /// of the panel.
    pub(crate) fn geometry(&self, panel: Rect) -> PolarGeometry {
        let panel_w = (panel.x1 - panel.x0).max(0.0);
        let panel_h = (panel.y1 - panel.y0).max(0.0);
        if panel_w <= 0.0 || panel_h <= 0.0 {
            return PolarGeometry {
                cx: panel.x0,
                cy: panel.y0,
                r_outer: 0.0,
                r_inner: 0.0,
            };
        }

        let (cx, cy, max_radius) = if self.fit_to_bbox {
            // Fit the projected bbox into the panel preserving
            // aspect. Asymmetric sweeps land their centre off-panel-
            // centre so the swept region fills the panel.
            let (min_x, min_y, max_x, max_y) = self.bounding_box_units();
            let bbox_w = (max_x - min_x).max(f64::EPSILON);
            let bbox_h = (max_y - min_y).max(f64::EPSILON);
            let scale = (panel_w / bbox_w).min(panel_h / bbox_h);
            let scaled_bbox_w = bbox_w * scale;
            let scaled_bbox_h = bbox_h * scale;
            let bbox_x0_px = panel.x0 + (panel_w - scaled_bbox_w) * 0.5;
            let bbox_y0_px = panel.y0 + (panel_h - scaled_bbox_h) * 0.5;
            let centre_rel_x = -min_x / bbox_w;
            let centre_rel_y = -min_y / bbox_h;
            // Screen y flips (math y up → screen y down).
            let cx = bbox_x0_px + centre_rel_x * scaled_bbox_w;
            let cy = bbox_y0_px + (1.0 - centre_rel_y) * scaled_bbox_h;
            (cx, cy, scale)
        } else {
            // Fit-to-bbox disabled: centre on the panel's geometric
            // centre with the largest inscribed disk. Lets multiple
            // polar projections share a panel (concentric nesting,
            // overlapping partial arcs).
            let cx = panel.x0 + panel_w * 0.5;
            let cy = panel.y0 + panel_h * 0.5;
            let max_radius = panel_w.min(panel_h) * 0.5;
            (cx, cy, max_radius)
        };

        let r_outer = max_radius * self.outer_radius_frac;
        let r_inner = r_outer * self.inner_radius_frac;

        PolarGeometry {
            cx,
            cy,
            r_outer,
            r_inner,
        }
    }

    /// The screen point at polar `(radius, theta)` around `centre`.
    ///
    /// Screen y grows downward while theta is measured
    /// counter-clockwise, so the y term is subtracted. Chrome builds
    /// every ring, spoke and label anchor through this, which keeps
    /// that one sign convention in a single place.
    pub(crate) fn polar_point(
        centre: crate::geometry::Point,
        radius: f64,
        theta: f64,
    ) -> crate::geometry::Point {
        crate::geometry::Point::new(
            centre.x + radius * theta.cos(),
            centre.y - radius * theta.sin(),
        )
    }

    /// Map a theta fraction to the radians angle.
    pub(crate) fn theta_for_frac(&self, frac: f64) -> f64 {
        self.theta_start + frac * (self.theta_end - self.theta_start)
    }

    /// Route a geom's positional `(x, y)` channel fractions to
    /// `(theta_frac, r_frac)` per this projection's `angle_channel` /
    /// `radius_channel`.
    ///
    /// Geoms always pass their first spatial channel (`"x"`) then their
    /// second (`"y"`); this decides which one is theta. With the default
    /// (`angle_channel = "x"`) that is `(x, y)`; setting
    /// `angle_channel = "y"` swaps to `(y, x)` so the y channel drives
    /// the angle (e.g. a value-on-`y` pie). Consistent with the scale
    /// routing in [`Projection::consume_channels`], so geometry and
    /// chrome agree on which axis is angular.
    pub(crate) fn theta_r_from_xy(&self, x: f64, y: f64) -> (f64, f64) {
        if self.angle_channel == "y" || self.radius_channel == "x" {
            (y, x)
        } else {
            (x, y)
        }
    }

    /// Project a (theta_frac, radius_frac) pair to pixel space.
    /// For chord-style projections with categories the (theta_frac,
    /// r_frac=1) image is the polygon — not the inscribed circle —
    /// so a point between two adjacent breaks lands on the polygon
    /// edge connecting them. See [`Self::unit_position`].
    pub(crate) fn project_frac(&self, panel: Rect, theta_frac: f64, r_frac: f64) -> (f64, f64) {
        let g = self.geometry(panel);
        let (ux, uy) = self.unit_position(theta_frac);
        let r = g.r_inner + r_frac * (g.r_outer - g.r_inner);
        // Math-convention angles + screen-y-down: `+sin` lifts visually,
        // hence the `cy -` (not `cy +`).
        (g.cx + r * ux, g.cy - r * uy)
    }

    /// Map a theta fraction to a unit-radius (cos θ, sin θ) position
    /// on the projection's outer boundary. Geodesic edge style uses
    /// the standard circle math; chord edge style returns a position
    /// on the polygon defined by [`Self::theta_break_fracs`] (and the
    /// sweep endpoints for partial arcs), interpolated linearly in
    /// cartesian space between adjacent polygon vertices.
    ///
    /// Returned y is math convention (positive up); the caller flips
    /// it to screen convention.
    pub(crate) fn unit_position(&self, theta_frac: f64) -> (f64, f64) {
        if matches!(self.edge_style, PolarEdgeStyle::Chord) && !self.theta_break_fracs.is_empty() {
            self.chord_unit_position(theta_frac)
        } else {
            let theta = self.theta_for_frac(theta_frac);
            (theta.cos(), theta.sin())
        }
    }

    /// True when the angular sweep covers a complete turn, which makes
    /// `theta_frac` cyclic — frac 1 and frac 0 land on the same angle,
    /// so the domain has a **seam** there rather than two free ends.
    pub fn is_full_circle(&self) -> bool {
        ((self.theta_end - self.theta_start).abs() - std::f64::consts::TAU).abs() < 1e-6
    }

    fn chord_unit_position(&self, theta_frac: f64) -> (f64, f64) {
        let is_full_circle = self.is_full_circle();

        // A cyclic domain repeats every turn, so a fraction outside
        // `[0, 1)` names the same polygon position as its reduction —
        // frac 1.2 is the Dec→Jan wrap edge again, not a point beyond
        // it. Without this a multi-turn line (a spiral over several
        // years) would extrapolate off the polygon instead of winding
        // round it. Partial arcs have no repeat: out-of-range
        // fractions clamp to the nearest sweep endpoint below.
        let theta_frac = if is_full_circle {
            theta_frac.rem_euclid(1.0)
        } else {
            theta_frac
        };

        // Build the polygon vertex list, sorted by frac. For partial
        // arcs include 0.0 and 1.0 as sweep endpoints so points
        // between theta_start/end and the first/last break also land
        // on the polygon.
        let mut verts: Vec<(f64, (f64, f64))> =
            Vec::with_capacity(self.theta_break_fracs.len() + 2);
        if !is_full_circle {
            let th = self.theta_for_frac(0.0);
            verts.push((0.0, (th.cos(), th.sin())));
        }
        for &b in &self.theta_break_fracs {
            let th = self.theta_for_frac(b);
            verts.push((b, (th.cos(), th.sin())));
        }
        if !is_full_circle {
            let th = self.theta_for_frac(1.0);
            verts.push((1.0, (th.cos(), th.sin())));
        }
        verts.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

        if verts.is_empty() {
            let th = self.theta_for_frac(theta_frac);
            return (th.cos(), th.sin());
        }

        let t = theta_frac;

        // Try each interior edge first.
        for w in verts.windows(2) {
            let (f_lo, p_lo) = w[0];
            let (f_hi, p_hi) = w[1];
            if t >= f_lo && t <= f_hi && f_hi > f_lo {
                let u = (t - f_lo) / (f_hi - f_lo);
                return (
                    p_lo.0 * (1.0 - u) + p_hi.0 * u,
                    p_lo.1 * (1.0 - u) + p_hi.1 * u,
                );
            }
        }

        if is_full_circle {
            // Wrap edge: from the last vertex (highest frac) cyclically
            // back to the first (lowest frac). t is in [0, verts[0].0)
            // or (verts.last().0, 1].
            let n = verts.len();
            let (f_lo, p_lo) = verts[n - 1];
            let (f_hi, p_hi) = verts[0];
            let total = (1.0 - f_lo) + f_hi;
            let u = if t >= f_lo {
                (t - f_lo) / total
            } else {
                (1.0 - f_lo + t) / total
            };
            (
                p_lo.0 * (1.0 - u) + p_hi.0 * u,
                p_lo.1 * (1.0 - u) + p_hi.1 * u,
            )
        } else {
            // Outside the polygon's frac range — clamp to the nearest
            // endpoint vertex.
            if t < verts[0].0 {
                verts[0].1
            } else {
                verts.last().unwrap().1
            }
        }
    }
}

/// Computed inscribed-disk geometry for a [`PolarProjection`] on a
/// specific panel rect. Exposed at `pub(crate)` so the chrome renderer
/// (`crate::plot::chrome::polar`) can reuse it without recomputing.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PolarGeometry {
    pub cx: f64,
    pub cy: f64,
    pub r_outer: f64,
    pub r_inner: f64,
}

/// Ternary projection — three channel fractions normalised to
/// barycentric weights and mapped onto an equilateral triangle
/// inscribed in the panel.
///
/// Reads three channels (`"x"`, `"y"`, `"z"` by default — see
/// [`Self::channels`]). Their fractions are normalised to sum to one
/// and interpreted as barycentric weights on the triangle's vertices:
/// channel 0 at the apex (top), channel 1 bottom-left, channel 2
/// bottom-right. Normalising inside the projection means the bound
/// scales can each map their own domain independently — compositional
/// data that already sums to one passes through unchanged, and data
/// that doesn't (parts-per-hundred, raw counts) is made compositional
/// at the projection. A row whose three fractions don't sum to a
/// positive finite value has no position; the projection reports
/// non-finite pixels and the geoms drop it like any other missing
/// position.
///
/// The map is **linear** in the sense [`Projection::is_linear`]
/// defines: normalisation is a projective map and the barycentric
/// combination is affine in its weights, so a straight line in
/// channel-fraction space stays straight in pixel space and connected
/// geoms need no densification.
///
/// Perimeter axis slots are left empty under this projection
/// ([`ChromeStrategy::InsidePanel`]); the triangle's outline and the
/// per-channel grid lines are drawn as in-panel chrome, and axes
/// ([`AxisPlacement::Ternary`]) run along the triangle's edges with
/// ticks, labels and titles pointing outward, into space reserved at
/// wire time (the same bleed mechanism polar uses).
///
/// [`AxisPlacement::Ternary`]: crate::plot::chrome::axis::AxisPlacement::Ternary
#[derive(Debug, Clone, PartialEq)]
pub struct TernaryProjection {
    /// Channel name read as the apex weight.
    channel_a: String,
    /// Channel name read as the bottom-left weight.
    channel_b: String,
    /// Channel name read as the bottom-right weight.
    channel_c: String,
}

/// Height-to-width ratio of an equilateral triangle: `√3 / 2`.
const SQRT_3_OVER_2: f64 = 0.866_025_403_784_438_6;

impl Default for TernaryProjection {
    fn default() -> Self {
        Self::new()
    }
}

impl TernaryProjection {
    /// Apex-up equilateral triangle reading channels `"x"` (apex),
    /// `"y"` (bottom-left) and `"z"` (bottom-right).
    pub fn new() -> Self {
        TernaryProjection {
            channel_a: "x".into(),
            channel_b: "y".into(),
            channel_c: "z".into(),
        }
    }

    /// Set the channel names read as the three barycentric weights, in
    /// apex / bottom-left / bottom-right order. Geoms pass their first
    /// three spatial channel fractions in `"x"`, `"y"`, `"z"` slot
    /// order; the names set here are the *bindings* the plot resolves
    /// scales and grids for, matching how
    /// [`PolarProjection::channels`] routes theta and radius.
    pub fn channels(
        mut self,
        a: impl Into<String>,
        b: impl Into<String>,
        c: impl Into<String>,
    ) -> Self {
        self.channel_a = a.into();
        self.channel_b = b.into();
        self.channel_c = c.into();
        self
    }

    /// Channel name read as the apex weight.
    pub fn channel_a(&self) -> &str {
        &self.channel_a
    }

    /// Channel name read as the bottom-left weight.
    pub fn channel_b(&self) -> &str {
        &self.channel_b
    }

    /// Channel name read as the bottom-right weight.
    pub fn channel_c(&self) -> &str {
        &self.channel_c
    }

    /// The triangle's vertices in panel pixels, in apex / bottom-left /
    /// bottom-right order — the same order the channels' weights
    /// combine in. The triangle is the largest equilateral one that
    /// fits the panel, centred in the slack of whichever dimension it
    /// doesn't fill.
    pub(crate) fn vertices(&self, panel: Rect) -> [Point; 3] {
        let panel_w = (panel.x1 - panel.x0).max(0.0);
        let panel_h = (panel.y1 - panel.y0).max(0.0);
        // The triangle's height is its binding dimension unless the
        // panel is too narrow to fit the matching width.
        let h = panel_h.min(panel_w * SQRT_3_OVER_2);
        let w = h / SQRT_3_OVER_2;
        let cx = panel.x0 + panel_w * 0.5;
        let top = panel.y0 + (panel_h - h) * 0.5;
        let bottom = top + h;
        [
            Point::new(cx, top),
            Point::new(cx - w * 0.5, bottom),
            Point::new(cx + w * 0.5, bottom),
        ]
    }

    /// Pixel position of barycentric weights `(a, b, c)` against the
    /// panel's triangle. Weights are used as given — normalisation is
    /// the caller's concern ([`Projection::project_to_panel_px`]
    /// normalises); the grid-line builder passes pre-normalised
    /// weights so its lines land exactly on the edges.
    pub(crate) fn barycentric_point(&self, panel: Rect, a: f64, b: f64, c: f64) -> (f64, f64) {
        let [va, vb, vc] = self.vertices(panel);
        (
            a * va.x + b * vb.x + c * vc.x,
            a * va.y + b * vb.y + c * vc.y,
        )
    }

    /// Project three channel fractions to pixel space: normalise to
    /// barycentric weights, then combine the vertices. Returns a
    /// non-finite position when the fractions don't sum to a positive
    /// finite value, so the caller drops the point.
    pub(crate) fn project_frac(&self, panel: Rect, a: f64, b: f64, c: f64) -> (f64, f64) {
        let sum = a + b + c;
        // `<= 0.0` or NaN (a non-finite input makes the sum non-finite).
        if sum.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) {
            return (f64::NAN, f64::NAN);
        }
        self.barycentric_point(panel, a / sum, b / sum, c / sum)
    }

    /// The panel aspect the triangle wants, as `(width, height)`.
    /// Equilateral geometry fixes this at `2 : √3` regardless of
    /// configuration.
    pub(crate) fn natural_aspect(&self) -> (f64, f64) {
        (2.0, 2.0 * SQRT_3_OVER_2)
    }
}

/// Custom drawing surface — arbitrary outline polygons plus
/// user-supplied graticules.
///
/// Coordinate math matches [`Projection::Cartesian`] exactly: the
/// `[x_frac, y_frac]` pair maps linearly to panel pixels. The outline
/// does not warp coordinates; it shapes the *drawing surface*
/// (panel clip + background fill + outline stroke). Graticules are
/// rendered as in-panel grid lines, each pre-clipped against the
/// outline via `clipper2` so they don't overdraw the boundary.
///
/// Both the outline and the graticules live in **data space** and are
/// resolved through the bound `x_channel` / `y_channel` scales at draw
/// time. When the scales zoom in past the natural extent of the
/// outline, the resolved rings are intersected with the visible panel
/// rect (the `[0, 1] × [0, 1]` channel-fraction rectangle) so the
/// drawing surface trims to whatever sliver is still visible.
///
/// Perimeter axis slots are left empty under this projection
/// ([`ChromeStrategy::InsidePanel`]); axis bindings on the plot are
/// validated but produce no chrome.
#[derive(Debug, Clone, PartialEq)]
pub struct CustomProjection {
    /// Outline in **data space**: zero or more polygons, each with one
    /// exterior ring plus zero or more interior rings (holes). Reuses
    /// [`crate::scales::geometry::Polygon`] so the same primitive that
    /// drives `GeometryGeom` (and the WKT / WKB / GeoJSON parsers)
    /// builds the outline. Every ring of every polygon is combined
    /// under EvenOdd, so holes cut out and an island sitting inside
    /// another polygon's hole fills again.
    pub outline: Vec<GeoPolygon>,
    /// Graticules running primarily along the **x** channel
    /// (meridians / vertical-ish lines), styled as **major** grid.
    /// Each entry is one polyline in data space.
    pub x_major: Vec<Vec<Coord>>,
    /// X-channel graticules styled as **minor** grid.
    pub x_minor: Vec<Vec<Coord>>,
    /// Graticules running primarily along the **y** channel
    /// (parallels / horizontal-ish lines), styled as **major** grid.
    pub y_major: Vec<Vec<Coord>>,
    /// Y-channel graticules styled as **minor** grid.
    pub y_minor: Vec<Vec<Coord>>,
    /// Channel name resolved as the x coordinate. Defaults to `"x"`.
    pub x_channel: String,
    /// Channel name resolved as the y coordinate. Defaults to `"y"`.
    pub y_channel: String,
}

impl CustomProjection {
    /// Construct from the data-space outline polygons. Graticules
    /// default to empty; channel names default to `"x"` and `"y"`.
    pub fn new(outline: impl IntoIterator<Item = GeoPolygon>) -> Self {
        Self {
            outline: outline.into_iter().collect(),
            x_major: Vec::new(),
            x_minor: Vec::new(),
            y_major: Vec::new(),
            y_minor: Vec::new(),
            x_channel: "x".to_string(),
            y_channel: "y".to_string(),
        }
    }

    /// Replace the x-major graticule set.
    pub fn x_major(mut self, lines: impl IntoIterator<Item = Vec<Coord>>) -> Self {
        self.x_major = lines.into_iter().collect();
        self
    }

    /// Replace the x-minor graticule set.
    pub fn x_minor(mut self, lines: impl IntoIterator<Item = Vec<Coord>>) -> Self {
        self.x_minor = lines.into_iter().collect();
        self
    }

    /// Replace the y-major graticule set.
    pub fn y_major(mut self, lines: impl IntoIterator<Item = Vec<Coord>>) -> Self {
        self.y_major = lines.into_iter().collect();
        self
    }

    /// Replace the y-minor graticule set.
    pub fn y_minor(mut self, lines: impl IntoIterator<Item = Vec<Coord>>) -> Self {
        self.y_minor = lines.into_iter().collect();
        self
    }

    /// Override the channel names used to resolve outline + graticule
    /// data through the scale registry.
    pub fn channels(mut self, x: impl Into<String>, y: impl Into<String>) -> Self {
        self.x_channel = x.into();
        self.y_channel = y.into();
        self
    }

    /// Resolve every outline polygon (exteriors + holes) through the
    /// supplied scales, then intersect with the panel rect
    /// `[0, 1] × [0, 1]` so a zoomed-in scale trims the drawing surface
    /// to whatever's still visible. Returns the trimmed rings in
    /// channel-fraction space under EvenOdd — empty if the outline lies
    /// entirely outside the visible panel; possibly with more or fewer
    /// rings than the input (clipper2 can split a concave shape or
    /// absorb a hole that ended up outside the clipped exterior). A
    /// polygon whose exterior degenerates to fewer than three vertices
    /// drops out along with its holes.
    pub fn resolved_outline_fracs(
        &self,
        x_scale: Option<&crate::plot::scale::Scale>,
        y_scale: Option<&crate::plot::scale::Scale>,
    ) -> Vec<Vec<Coord>> {
        let mut rings: Vec<Vec<Coord>> = Vec::new();
        for polygon in &self.outline {
            let exterior = resolve_ring(&polygon.exterior, x_scale, y_scale);
            if exterior.len() < 3 {
                continue;
            }
            rings.push(exterior);
            for interior in &polygon.interiors {
                let ring = resolve_ring(interior, x_scale, y_scale);
                if ring.len() >= 3 {
                    rings.push(ring);
                }
            }
        }
        clip_outline_to_unit_rect(&rings)
    }

    /// Resolve one graticule polyline through the supplied scales.
    /// No clipping — the caller pipes the result through
    /// [`crate::primitives::clip_polylines_to_polygon`] against the
    /// trimmed outline rings.
    // Used by the panel-chrome renderer in `src/plot/chrome/panel.rs`,
    // which is `text`-gated; in `--no-default-features` builds the
    // helper has no caller in-tree.
    #[allow(dead_code)]
    pub(crate) fn resolve_graticule(
        &self,
        line: &[Coord],
        x_scale: Option<&crate::plot::scale::Scale>,
        y_scale: Option<&crate::plot::scale::Scale>,
    ) -> Vec<Coord> {
        resolve_ring(line, x_scale, y_scale)
    }
}

/// Per-vertex `(x, y)` data → channel-fraction resolution. Pass-through
/// in identity mode (`None` scale → fraction equals the raw f64). NaN
/// vertices are dropped — they have no meaningful projected location.
fn resolve_ring(
    ring: &[Coord],
    x_scale: Option<&crate::plot::scale::Scale>,
    y_scale: Option<&crate::plot::scale::Scale>,
) -> Vec<Coord> {
    use crate::plot::geom::resolve::resolve_position;
    use crate::plot::value::Value;
    let mut out = Vec::with_capacity(ring.len());
    for (x, y) in ring {
        let xf = resolve_position(&Value::Number(*x), x_scale, 0.0);
        let yf = resolve_position(&Value::Number(*y), y_scale, 0.0);
        if xf.is_finite() && yf.is_finite() {
            out.push((xf, yf));
        }
    }
    out
}

/// Trim a set of rings (channel-fraction space) against the unit rect
/// `[0, 1] × [0, 1]`. Routes through
/// [`crate::primitives::intersect_polygons`] under EvenOdd.
fn clip_outline_to_unit_rect(rings: &[Vec<Coord>]) -> Vec<Vec<Coord>> {
    if rings.is_empty() {
        return Vec::new();
    }
    use crate::geometry::Point;
    use crate::primitives::intersect_polygons;

    let ring_pts: Vec<Vec<Point>> = rings
        .iter()
        .map(|ring| ring.iter().map(|(x, y)| Point::new(*x, *y)).collect())
        .collect();
    let subject_rings: Vec<&[Point]> = ring_pts.iter().map(|ring| ring.as_slice()).collect();
    let unit_rect = [
        Point::new(0.0, 0.0),
        Point::new(1.0, 0.0),
        Point::new(1.0, 1.0),
        Point::new(0.0, 1.0),
    ];
    let clip_rings: [&[Point]; 1] = [&unit_rect];
    let trimmed = intersect_polygons(&subject_rings, &clip_rings);
    trimmed
        .into_iter()
        .map(|ring| ring.into_iter().map(|p| (p.x, p.y)).collect())
        .collect()
}

impl Projection {
    /// Convenience: the default Cartesian projection.
    pub const fn cartesian() -> Self {
        Projection::Cartesian
    }

    /// Full clockwise polar projection from 12 o'clock. See
    /// [`PolarProjection::full_circle`].
    pub fn polar() -> Self {
        Projection::Polar(PolarProjection::full_circle())
    }

    /// Half-disk gauge projection. See [`PolarProjection::gauge`].
    pub fn gauge() -> Self {
        Projection::Polar(PolarProjection::gauge())
    }

    /// Radar / spider chart projection — chord-style edges + polygon
    /// grid. `n_categories` is the number of evenly-spaced theta
    /// vertices. See [`PolarProjection::radar`].
    pub fn radar(n_categories: usize) -> Self {
        Projection::Polar(PolarProjection::radar(n_categories))
    }

    /// Custom drawing surface from a set of data-space outline
    /// polygons. See [`CustomProjection`].
    pub fn custom(outline: impl IntoIterator<Item = GeoPolygon>) -> Self {
        Projection::Custom(CustomProjection::new(outline))
    }

    /// Ternary projection on an inscribed equilateral triangle. See
    /// [`TernaryProjection`].
    pub fn ternary() -> Self {
        Projection::Ternary(TernaryProjection::new())
    }

    /// Channel names this projection reads, in argument order for
    /// [`Self::project_to_panel_px`]. The returned slice borrows from
    /// `self` so configured channel names (Polar's angle/radius
    /// names) flow through without allocation by the projection. The
    /// `Vec` itself is a small per-call allocation; this is metadata
    /// (rare) and not called in the per-row hot loop.
    pub fn consume_channels(&self) -> Vec<&str> {
        match self {
            Projection::Cartesian => vec!["x", "y"],
            Projection::Polar(p) => vec![p.angle_channel.as_str(), p.radius_channel.as_str()],
            Projection::Custom(c) => vec![c.x_channel.as_str(), c.y_channel.as_str()],
            Projection::Ternary(t) => vec![
                t.channel_a.as_str(),
                t.channel_b.as_str(),
                t.channel_c.as_str(),
            ],
        }
    }

    /// Number of channel fractions [`Self::project_to_panel_px`]
    /// consumes — two for every projection except
    /// [`Projection::Ternary`], which reads three. Geoms use this to
    /// size their per-vertex fraction buffer and to know whether a
    /// third spatial channel participates.
    pub const fn arity(&self) -> usize {
        match self {
            Projection::Ternary(_) => 3,
            _ => 2,
        }
    }

    /// Normalise a channel-fraction triple into the domain the spline
    /// geoms solve in, in place. Projections whose fraction space is
    /// already affine (everything except Ternary) leave the triple
    /// untouched; Ternary rescales it to barycentric weights summing
    /// to one, so the affine combinations spline evaluation performs
    /// stay inside the simplex. A triple whose fractions don't sum to
    /// a positive finite value becomes all-NaN, so the caller drops
    /// the row.
    pub(crate) fn normalize_domain(&self, frac: &mut [f64; 3]) {
        if let Projection::Ternary(_) = self {
            let sum = frac[0] + frac[1] + frac[2];
            if sum.partial_cmp(&0.0) == Some(std::cmp::Ordering::Greater) {
                frac[0] /= sum;
                frac[1] /= sum;
                frac[2] /= sum;
            } else {
                *frac = [f64::NAN; 3];
            }
        }
    }

    /// The third fraction slot of a normalised spline-domain sample,
    /// recovered from its first two slots. Spline evaluation combines
    /// control points with affine weights (they sum to one), so under
    /// a normalising projection the third slot of any sample is
    /// determined by the first two — for Ternary, `1 − x − y`. For
    /// every other projection the third slot is unconsumed and this
    /// returns `0.0`.
    pub(crate) fn complete_domain(&self, x: f64, y: f64) -> f64 {
        match self {
            Projection::Ternary(_) => 1.0 - x - y,
            _ => 0.0,
        }
    }

    /// Map a geom's `(x, y)` panel-fractions to a pixel position inside
    /// `panel`: position 0 = the `"x"` channel fraction, position 1 =
    /// the `"y"` channel fraction (the order every geom passes).
    /// [`Projection::Ternary`] additionally reads position 2 (the `"z"`
    /// channel fraction) as its third barycentric weight.
    ///
    /// For Polar, `angle_channel` / `radius_channel` decide which of
    /// those two feeds theta vs radius (see
    /// `theta_r_from_xy`), so a projection with
    /// `angle_channel = "y"` puts the y channel on theta. This mirrors
    /// how [`Self::consume_channels`] routes the scales for chrome, so
    /// geometry and axes agree.
    ///
    /// Missing channels default to `0.0` — except under Ternary, where
    /// a missing third fraction leaves the weights summing short and
    /// the point lands on the edge opposite the missing vertex (or
    /// nowhere, when all three are missing). Extra channels are
    /// ignored.
    pub fn project_to_panel_px(&self, panel: Rect, channels: &[f64]) -> (f64, f64) {
        let x_frac = channels.first().copied().unwrap_or(0.0);
        let y_frac = channels.get(1).copied().unwrap_or(0.0);
        match self {
            Projection::Cartesian | Projection::Custom(_) => {
                let panel_w = panel.x1 - panel.x0;
                let panel_h = panel.y1 - panel.y0;
                // y flips: panel_rect.y0 is the TOP edge of the panel
                // (smaller pixel value); y_frac=0 should map to the
                // BOTTOM (panel_rect.y1).
                (panel.x0 + x_frac * panel_w, panel.y1 - y_frac * panel_h)
            }
            Projection::Polar(p) => {
                let (theta_frac, r_frac) = p.theta_r_from_xy(x_frac, y_frac);
                p.project_frac(panel, theta_frac, r_frac)
            }
            Projection::Ternary(t) => {
                let z_frac = channels.get(2).copied().unwrap_or(0.0);
                t.project_frac(panel, x_frac, y_frac, z_frac)
            }
        }
    }

    /// Where this projection wants its axis chrome drawn.
    pub const fn chrome_strategy(&self) -> ChromeStrategy {
        match self {
            Projection::Cartesian => ChromeStrategy::PatchSlots,
            Projection::Polar(_) | Projection::Custom(_) | Projection::Ternary(_) => {
                ChromeStrategy::InsidePanel
            }
        }
    }

    /// `true` when channel-space straight lines map to panel-space
    /// straight lines. Cartesian, Custom and Ternary are linear;
    /// Polar is not. Ternary qualifies because its normalisation is a
    /// projective map and the barycentric combination affine in its
    /// weights — both preserve straight lines.
    ///
    /// Geoms that draw connected shapes (LineGeom, PolygonGeom,
    /// SegmentGeom, RectGeom, TextPathGeom) consult this to decide
    /// whether to densify their edges before stroking. For linear
    /// projections they take the fast path (project the endpoints and
    /// stroke a straight segment); for non-linear projections they
    /// insert interior sample points via [`Self::interpolate_segment`]
    /// so the rendered polyline follows the projected geodesic instead
    /// of cutting across it as a chord.
    pub const fn is_linear(&self) -> bool {
        matches!(
            self,
            Projection::Cartesian | Projection::Custom(_) | Projection::Ternary(_)
        )
    }

    /// Borrow the polar projection's config, if this is one.
    pub fn as_polar(&self) -> Option<&PolarProjection> {
        match self {
            Projection::Polar(p) => Some(p),
            _ => None,
        }
    }

    /// Borrow the custom projection's config, if this is one.
    pub fn as_custom(&self) -> Option<&CustomProjection> {
        match self {
            Projection::Custom(c) => Some(c),
            _ => None,
        }
    }

    /// Borrow the ternary projection's config, if this is one.
    pub fn as_ternary(&self) -> Option<&TernaryProjection> {
        match self {
            Projection::Ternary(t) => Some(t),
            _ => None,
        }
    }

    /// For a channel-space line segment from `start` to `end`, append
    /// **interior** sample points (in panel pixels) to `out`. Does NOT
    /// include either endpoint — the caller projects those directly
    /// via [`Self::project_to_panel_px`] and pushes them.
    ///
    /// For [linear](Self::is_linear) projections this is a no-op
    /// (interior of a straight segment needs no extra samples). For
    /// non-linear projections the implementation chooses an appropriate
    /// sample count to approximate the geodesic to within reasonable
    /// visual error.
    ///
    /// **Recommended geom usage** (LineGeom, PolygonGeom, etc.):
    ///
    /// ```ignore
    /// let is_linear = ctx.projection.is_linear();
    /// let mut interior = Vec::new();
    /// let mut prev_channels: Option<[f64; 2]> = None;
    /// for vertex in row_iter {
    ///     let curr = [vertex.x_frac, vertex.y_frac];
    ///     if !is_linear {
    ///         if let Some(prev) = prev_channels {
    ///             interior.clear();
    ///             ctx.projection.interpolate_segment(panel, &prev, &curr, &mut interior);
    ///             for (px, py) in &interior {
    ///                 polyline.push(Point::new(*px, *py));
    ///             }
    ///         }
    ///     }
    ///     let (px, py) = ctx.projection.project_to_panel_px(panel, &curr);
    ///     polyline.push(Point::new(px, py));
    ///     prev_channels = Some(curr);
    /// }
    /// ```
    ///
    /// **Offsets and the densification path.** Per-row pixel offsets
    /// (`x_offset` / `y_offset`) apply to the vertex points only;
    /// interior densified points sit on the un-offset geodesic. This
    /// produces correct visuals when offsets are zero (the common
    /// case) and is "close enough" for small offsets. Large offsets
    /// combined with non-linear projections would visibly kink at
    /// each vertex — out of scope for v1.
    pub fn interpolate_segment(
        &self,
        panel: Rect,
        start_channels: &[f64],
        end_channels: &[f64],
        out: &mut Vec<(f64, f64)>,
    ) {
        // Delegate to the t-aware variant and drop the fractions —
        // single implementation, one chord-error calculation.
        let mut samples: Vec<InteriorSample> = Vec::new();
        self.interpolate_segment_with_t(panel, start_channels, end_channels, &mut samples);
        for s in samples {
            out.push((s.px, s.py));
        }
    }

    /// Like [`Self::interpolate_segment`], but for the **synthetic
    /// closing edge** of a ring — the edge a geom adds from a ring's
    /// last vertex back to its first.
    ///
    /// On a polar projection whose sweep is a full turn, `theta_frac`
    /// is cyclic: frac 1 and frac 0 are the same angle, so the
    /// angular domain has a seam. A ring's closing edge is expected to
    /// close the outline along the perimeter, which means crossing
    /// that seam whenever the two endpoints sit further apart the
    /// direct way than the way round through it. This variant
    /// interpolates through the seam in that case; every other
    /// projection and every other edge behaves exactly as
    /// [`Self::interpolate_segment`].
    ///
    /// Only ring closure gets this treatment. An ordinary edge between
    /// two supplied vertices spans the angular distance the data
    /// states — a bar covering the whole theta domain sweeps the whole
    /// circle, and a radar polyline running backwards over several
    /// categories retraces those spokes.
    pub fn interpolate_closing_segment(
        &self,
        panel: Rect,
        start_channels: &[f64],
        end_channels: &[f64],
        out: &mut Vec<(f64, f64)>,
    ) {
        let mut samples: Vec<InteriorSample> = Vec::new();
        self.interpolate_closing_segment_with_t(panel, start_channels, end_channels, &mut samples);
        for s in samples {
            out.push((s.px, s.py));
        }
    }

    /// Unwrap a closed ring's angular coordinate so the lap walks
    /// continuously across the seam: under a full-circle polar
    /// projection every vertex's theta fraction is shifted by whole
    /// turns so cyclically consecutive vertices — including the
    /// closing edge — take the short way round. The shifted fractions
    /// leave `[0, 1]`, which the projection maps linearly past the
    /// seam. Smoothed-ring geoms call this before fitting, since the
    /// smoothing itself interpolates the angular coordinate. No-op
    /// for any other projection, and for a ring winding a full turn:
    /// one theta value per vertex cannot make every edge of a
    /// full-turn ring short.
    pub fn unwrap_closed_ring(&self, ring: &mut [Point]) {
        let Projection::Polar(p) = self else {
            return;
        };
        if !p.is_full_circle() || ring.len() < 2 {
            return;
        }

        let n = ring.len();
        let thetas: Vec<f64> = ring
            .iter()
            .map(|pt| p.theta_r_from_xy(pt.x, pt.y).0)
            .collect();

        // Wrapped deltas between cyclically consecutive vertices.
        let wrapped = |d: f64| d - d.round();
        let winding: f64 = (0..n)
            .map(|i| wrapped(thetas[(i + 1) % n] - thetas[i]))
            .sum();
        if winding.round() != 0.0 {
            return;
        }

        let mut unwrapped = thetas[0];
        for i in 1..n {
            unwrapped += wrapped(thetas[i] - thetas[i - 1]);
            let r = p.theta_r_from_xy(ring[i].x, ring[i].y).1;
            let (x, y) = p.theta_r_from_xy(unwrapped, r);
            ring[i] = Point::new(x, y);
        }
    }

    /// Seam-aware counterpart of
    /// [`Self::interpolate_segment_with_t`], used for a ring's
    /// synthetic closing edge. See
    /// [`Self::interpolate_closing_segment`] for when the two differ;
    /// the emitted `t` fractions run `0 → 1` from the last vertex to
    /// the first either way, so per-vertex channels lerp the same.
    pub fn interpolate_closing_segment_with_t(
        &self,
        panel: Rect,
        start_channels: &[f64],
        end_channels: &[f64],
        out: &mut Vec<InteriorSample>,
    ) {
        self.interpolate_channel_segment(panel, start_channels, end_channels, true, out);
    }

    /// Like [`Self::interpolate_segment`] but also emits each interior
    /// sample's channel-space `t` fraction (`0 < t < 1`, exclusive of
    /// both endpoints).
    ///
    /// Geoms that carry **per-vertex auxiliary channels** that need
    /// to be interpolated across densified interior points use the
    /// `t` to lerp their channels:
    ///
    /// - per-vertex linewidth (variable-width strokes, ribbons)
    /// - per-vertex colour (gradient strokes, ribbon meshes)
    /// - per-vertex alpha / opacity
    ///
    /// ```ignore
    /// // Per-vertex ribbon usage:
    /// let mut samples = Vec::new();
    /// ctx.projection.interpolate_segment_with_t(
    ///     panel, &prev_ch, &curr_ch, &mut samples,
    /// );
    /// for s in &samples {
    ///     points.push(Point::new(s.px, s.py));
    ///     colors.push(lerp_color(prev_color, curr_color, s.t, stroke_space));
    ///     widths.push(prev_width + s.t * (curr_width - prev_width));
    /// }
    /// ```
    ///
    /// Geoms with **per-mark** auxiliary channels (all current geoms —
    /// `LineGeom` resolves stroke/linewidth at `i0` for the whole
    /// mark) don't need the `t`; use the simpler
    /// [`Self::interpolate_segment`].
    pub fn interpolate_segment_with_t(
        &self,
        panel: Rect,
        start_channels: &[f64],
        end_channels: &[f64],
        out: &mut Vec<InteriorSample>,
    ) {
        self.interpolate_channel_segment(panel, start_channels, end_channels, false, out);
    }

    /// Shared densification body. `closing` marks the segment as a
    /// ring's synthetic closing edge, which is what licenses crossing
    /// the theta seam on a cyclic polar domain.
    fn interpolate_channel_segment(
        &self,
        panel: Rect,
        start_channels: &[f64],
        end_channels: &[f64],
        closing: bool,
        out: &mut Vec<InteriorSample>,
    ) {
        match self {
            Projection::Cartesian | Projection::Custom(_) | Projection::Ternary(_) => {
                // No-op: straight segments need no interior samples.
            }
            Projection::Polar(p) => {
                // Callers pass `[x, y]`; route to theta/radius per the
                // configured channels (matches `project_to_panel_px`).
                let (theta_a_frac, r_a_frac) = p.theta_r_from_xy(
                    start_channels.first().copied().unwrap_or(0.0),
                    start_channels.get(1).copied().unwrap_or(0.0),
                );
                let (mut theta_b_frac, r_b_frac) = p.theta_r_from_xy(
                    end_channels.first().copied().unwrap_or(0.0),
                    end_channels.get(1).copied().unwrap_or(0.0),
                );

                // Ring closure on a cyclic domain: take the way round
                // through the seam when it's the shorter one, so the
                // edge closes the perimeter instead of retracing the
                // interior. `theta_b_frac` leaves `[0, 1]` here —
                // `theta_for_frac` extends linearly past the seam and
                // `chord_unit_position` continues along its wrap edge,
                // so both edge styles project it correctly.
                if closing && p.is_full_circle() {
                    let direct = theta_b_frac - theta_a_frac;
                    if direct > 0.5 {
                        theta_b_frac -= 1.0;
                    } else if direct < -0.5 {
                        theta_b_frac += 1.0;
                    }
                }

                match p.edge_style {
                    PolarEdgeStyle::Geodesic => {
                        polar_geodesic_samples(
                            p,
                            panel,
                            theta_a_frac,
                            r_a_frac,
                            theta_b_frac,
                            r_b_frac,
                            out,
                        );
                    }
                    PolarEdgeStyle::Chord => {
                        polar_chord_samples(
                            p,
                            panel,
                            theta_a_frac,
                            r_a_frac,
                            theta_b_frac,
                            r_b_frac,
                            out,
                        );
                    }
                }
            }
        }
    }
}

/// Geodesic densification: insert interior samples along the projected
/// arc so chord error stays below [`CHORD_ERROR_PX`].
fn polar_geodesic_samples(
    p: &PolarProjection,
    panel: Rect,
    theta_a_frac: f64,
    r_a_frac: f64,
    theta_b_frac: f64,
    r_b_frac: f64,
    out: &mut Vec<InteriorSample>,
) {
    let theta_a = p.theta_for_frac(theta_a_frac);
    let theta_b = p.theta_for_frac(theta_b_frac);
    let theta_delta = (theta_b - theta_a).abs();

    // Radial line (constant theta) projects to a straight pixel-space
    // line, needs no densification.
    if theta_delta < 1e-9 {
        return;
    }

    // Two criteria combine to pick `n_steps`:
    //
    // 1. **Chord-error bound** for a spiral segment (varying r).
    //    Expanding midpoint-vs-chord deviation to second order:
    //
    //      angular:  R_local · (Δθ/n)² / 8   ≈ |cos(θ_m)| component
    //      spiral:   |Δr/n · Δθ/n| / 4       ≈ |sin(θ_m)| component
    //
    //    Both scale as 1/n². The angular term uses the *local*
    //    radius, which on the high-r side of a varying-r segment can
    //    be up to 2× the segment average — bound with `r_max`. The
    //    spiral term vanishes when r is constant (recovers the
    //    standard arc formula) and dominates for diagonal segments.
    //
    // 2. **Angular cap** — `Δθ_step ≤ MAX_THETA_STEP_RAD`. Chord
    //    error alone permits ~3° per step at typical r and stops
    //    there because perpendicular deviation is sub-pixel; but on
    //    filled boundaries (RibbonGeom, PolygonGeom) consecutive
    //    polyline edges meet at 3° corners that read as polygonal
    //    facets against the high-contrast fill edge. AA softens the
    //    elbow on strokes (so the chord-error budget alone is
    //    enough there) but not on a hard fill edge.
    let g = p.geometry(panel);
    let r_a_px = g.r_inner + r_a_frac * (g.r_outer - g.r_inner);
    let r_b_px = g.r_inner + r_b_frac * (g.r_outer - g.r_inner);
    let r_max_px = r_a_px.max(r_b_px).max(1.0);
    let dr_px = (r_b_px - r_a_px).abs();
    let err_n1 = r_max_px * theta_delta * theta_delta / 8.0 + dr_px * theta_delta / 4.0;
    let n_chord = ((err_n1 / CHORD_ERROR_PX).sqrt().ceil() as usize).max(1);
    let n_angle = (theta_delta / MAX_THETA_STEP_RAD).ceil() as usize;
    let n_steps = n_chord.max(n_angle).clamp(1, MAX_INTERPOLATION_STEPS);

    for i in 1..n_steps {
        let t = i as f64 / n_steps as f64;
        let theta_frac_i = theta_a_frac + t * (theta_b_frac - theta_a_frac);
        let r_frac_i = r_a_frac + t * (r_b_frac - r_a_frac);
        let (px, py) = p.project_frac(panel, theta_frac_i, r_frac_i);
        out.push(InteriorSample { px, py, t });
    }
}

/// Chord densification: emit one interior sample per break the segment
/// crosses, so the polyline bends at each category boundary instead of
/// cutting diagonally across spokes. Within a single between-break
/// span the chord is straight in pixel space; the non-linearity lives
/// purely at the break crossings.
///
/// When `theta_break_fracs` is empty (no categories configured), no
/// interior samples are emitted — the segment becomes a single
/// straight chord between the two projected endpoints. This degrades
/// gracefully to "naïve chord" rendering for callers that don't set
/// up breaks.
fn polar_chord_samples(
    p: &PolarProjection,
    panel: Rect,
    theta_a_frac: f64,
    r_a_frac: f64,
    theta_b_frac: f64,
    r_b_frac: f64,
    out: &mut Vec<InteriorSample>,
) {
    let theta_delta = theta_b_frac - theta_a_frac;
    // Same-theta segments: radial line, no break crossings possible.
    if !theta_delta.is_finite() || theta_delta.abs() < 1e-12 {
        return;
    }

    // Collect t values of break crossings, strictly in (0, 1). On a
    // cyclic domain a break is a spoke the segment crosses once per
    // turn, so every `break_frac + k` (integer `k`) inside the
    // segment's fraction span counts — both a seam-crossing closing
    // edge and a later turn of a multi-turn line run outside
    // `[0, 1]`. A partial arc has no repeat, so its breaks exist once.
    let cyclic = p.is_full_circle() && theta_delta.abs() <= MAX_CHORD_TURNS;
    let (frac_lo, frac_hi) = if theta_delta > 0.0 {
        (theta_a_frac, theta_b_frac)
    } else {
        (theta_b_frac, theta_a_frac)
    };
    let mut crossings: Vec<f64> = Vec::new();
    for &break_frac in &p.theta_break_fracs {
        let (k_lo, k_hi) = if cyclic {
            (
                (frac_lo - break_frac).ceil() as i64,
                (frac_hi - break_frac).floor() as i64,
            )
        } else {
            (0, 0)
        };
        for k in k_lo..=k_hi {
            let t = (break_frac + k as f64 - theta_a_frac) / theta_delta;
            if t > 1e-9 && t < 1.0 - 1e-9 {
                crossings.push(t);
            }
        }
    }
    // Sweep direction may be either sign — sort ascending so the
    // emitted samples are in segment order.
    crossings.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

    for t in crossings {
        let theta_frac_i = theta_a_frac + t * theta_delta;
        let r_frac_i = r_a_frac + t * (r_b_frac - r_a_frac);
        let (px, py) = p.project_frac(panel, theta_frac_i, r_frac_i);
        out.push(InteriorSample { px, py, t });
    }
}

/// One interior sample emitted by
/// [`Projection::interpolate_segment_with_t`]. Carries the projected
/// pixel position plus the channel-space `t` fraction so callers can
/// interpolate per-vertex auxiliary channels (linewidth, colour,
/// alpha, …) between the segment's two endpoint values.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InteriorSample {
    /// X pixel position.
    pub px: f64,
    /// Y pixel position.
    pub py: f64,
    /// Channel-space fraction along the segment, exclusive of both
    /// endpoints. For a segment A → B, `t = 0.5` means
    /// `0.5 * A + 0.5 * B` in channel space.
    pub t: f64,
}

/// Maximum chord-error tolerance (pixels) for [`Projection::interpolate_segment`].
/// Sub-pixel so the chord-approximation deviation from the true
/// projected curve stays below the pixel grid even at sub-pixel AA
/// precision — polar arcs look smooth at any zoom the panel itself
/// supports. Matches the bspline flattener's tolerance.
const CHORD_ERROR_PX: f64 = 0.25;

/// Maximum angular step per densified segment, in radians (1.5°).
/// Caps the tangent rotation between consecutive polyline edges so
/// filled boundaries (RibbonGeom, PolygonGeom) don't show polygonal
/// facets at row vertices. Sub-pixel chord error alone permits up to
/// ~3° per step at typical r — fine for AA-softened strokes, visible
/// on hard fill edges.
const MAX_THETA_STEP_RAD: f64 = std::f64::consts::PI / 120.0;

/// Hard upper bound on interior samples per segment. Protects against
/// degenerate inputs (huge angular extents, tiny radii) producing
/// unbounded work.
const MAX_INTERPOLATION_STEPS: usize = 720;

/// Widest fraction span, in turns, over which a chord-style segment
/// still gets a bend at every spoke it crosses. A single segment
/// winding further than this reads as a blur whichever way it's
/// drawn, so it falls back to the breaks' stated positions rather
/// than scaling the work with the span.
const MAX_CHORD_TURNS: f64 = 64.0;

/// True when `target` is in the sweep `[theta_start → theta_end]`
/// (going either CW or CCW depending on sign of the span). Accounts
/// for cyclic angle equivalence — `target ± k·2π` for small `k` is
/// considered the same physical angle.
fn angle_in_sweep(target: f64, theta_start: f64, theta_end: f64) -> bool {
    let span = theta_end - theta_start;
    if span.abs() < 1e-12 {
        return (target - theta_start).abs() < 1e-9;
    }
    for k in -2..=2 {
        let t_target = target + k as f64 * std::f64::consts::TAU;
        let t = (t_target - theta_start) / span;
        if (0.0..=1.0).contains(&t) {
            return true;
        }
    }
    false
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f64, b: f64, msg: &str) {
        assert!((a - b).abs() < 1e-9, "{msg}: {a} ≠ {b}");
    }

    fn panel_400_300() -> Rect {
        Rect::new(50.0, 30.0, 450.0, 330.0)
    }

    #[test]
    fn cartesian_is_default() {
        let p = Projection::default();
        assert_eq!(p, Projection::Cartesian);
    }

    #[test]
    fn cartesian_consume_channels() {
        let p = Projection::Cartesian;
        assert_eq!(p.consume_channels(), &["x", "y"]);
    }

    #[test]
    fn cartesian_chrome_strategy_is_patch_slots() {
        assert_eq!(
            Projection::Cartesian.chrome_strategy(),
            ChromeStrategy::PatchSlots
        );
    }

    #[test]
    fn cartesian_origin_maps_to_bottom_left() {
        // x_frac=0, y_frac=0 → (panel.x0, panel.y1).
        let panel = panel_400_300();
        let (px, py) = Projection::Cartesian.project_to_panel_px(panel, &[0.0, 0.0]);
        approx(px, panel.x0, "x");
        approx(py, panel.y1, "y (bottom)");
    }

    #[test]
    fn cartesian_corner_maps_to_top_right() {
        // x_frac=1, y_frac=1 → (panel.x1, panel.y0).
        let panel = panel_400_300();
        let (px, py) = Projection::Cartesian.project_to_panel_px(panel, &[1.0, 1.0]);
        approx(px, panel.x1, "x");
        approx(py, panel.y0, "y (top)");
    }

    #[test]
    fn cartesian_centre_maps_to_panel_centre() {
        let panel = panel_400_300();
        let (px, py) = Projection::Cartesian.project_to_panel_px(panel, &[0.5, 0.5]);
        approx(px, (panel.x0 + panel.x1) * 0.5, "x");
        approx(py, (panel.y0 + panel.y1) * 0.5, "y");
    }

    #[test]
    fn cartesian_matches_legacy_inline_math() {
        // For a sweep of (x_frac, y_frac) values, the projection's
        // output must equal the pre-refactor inline math byte-for-byte.
        let panel = panel_400_300();
        let panel_w = panel.x1 - panel.x0;
        let panel_h = panel.y1 - panel.y0;
        for x_frac in [-0.5, 0.0, 0.25, 0.5, 0.75, 1.0, 1.5] {
            for y_frac in [-0.5, 0.0, 0.5, 1.0, 1.5] {
                let (px, py) = Projection::Cartesian.project_to_panel_px(panel, &[x_frac, y_frac]);
                let expected_px = panel.x0 + x_frac * panel_w;
                let expected_py = panel.y1 - y_frac * panel_h;
                approx(px, expected_px, "px");
                approx(py, expected_py, "py");
            }
        }
    }

    #[test]
    fn cartesian_short_slice_defaults_to_zero() {
        let panel = panel_400_300();
        let (px, py) = Projection::Cartesian.project_to_panel_px(panel, &[]);
        approx(px, panel.x0, "px");
        approx(py, panel.y1, "py");
    }

    #[test]
    fn cartesian_extra_channels_are_ignored() {
        let panel = panel_400_300();
        let (px, py) = Projection::Cartesian.project_to_panel_px(panel, &[0.25, 0.5, 999.0, 999.0]);
        let panel_w = panel.x1 - panel.x0;
        let panel_h = panel.y1 - panel.y0;
        approx(px, panel.x0 + 0.25 * panel_w, "px");
        approx(py, panel.y1 - 0.5 * panel_h, "py");
    }

    #[test]
    fn cartesian_is_linear() {
        assert!(Projection::Cartesian.is_linear());
    }

    #[test]
    fn cartesian_interpolate_segment_is_noop() {
        let panel = panel_400_300();
        // Pre-populated `out` should be untouched — Cartesian appends
        // zero interior points.
        let mut out = vec![(999.0, 999.0)];
        Projection::Cartesian.interpolate_segment(panel, &[0.0, 0.0], &[1.0, 1.0], &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0], (999.0, 999.0));
    }

    // ── Polar ──

    fn square_panel() -> Rect {
        Rect::new(0.0, 0.0, 400.0, 400.0)
    }

    fn approx_pt(actual: (f64, f64), expected: (f64, f64), tol: f64, msg: &str) {
        assert!(
            (actual.0 - expected.0).abs() < tol && (actual.1 - expected.1).abs() < tol,
            "{msg}: actual={actual:?}, expected={expected:?}"
        );
    }

    #[test]
    fn polar_is_not_linear() {
        assert!(!Projection::polar().is_linear());
        assert!(!Projection::gauge().is_linear());
    }

    #[test]
    fn polar_chrome_strategy_is_inside_panel() {
        assert_eq!(
            Projection::polar().chrome_strategy(),
            ChromeStrategy::InsidePanel
        );
        assert_eq!(
            Projection::gauge().chrome_strategy(),
            ChromeStrategy::InsidePanel
        );
    }

    #[test]
    fn polar_default_consume_channels() {
        let p = Projection::polar();
        let chans = p.consume_channels();
        assert_eq!(chans, vec!["x", "y"]);
    }

    #[test]
    fn polar_zero_radius_maps_to_panel_centre() {
        // r_frac=0 with inner_radius_frac=0 → centre of inscribed disk.
        let panel = square_panel();
        let proj = Projection::polar();
        for theta_frac in [0.0, 0.1, 0.25, 0.5, 0.75, 1.0] {
            let pt = proj.project_to_panel_px(panel, &[theta_frac, 0.0]);
            approx_pt(pt, (200.0, 200.0), 1e-9, "centre");
        }
    }

    #[test]
    fn polar_default_full_radius_at_zero_theta_is_top() {
        // Default starts at theta = π/2 = 12 o'clock visually. r=1 →
        // top of inscribed disk.
        let panel = square_panel();
        let pt = Projection::polar().project_to_panel_px(panel, &[0.0, 1.0]);
        approx_pt(pt, (200.0, 0.0), 1e-9, "12 o'clock top");
    }

    #[test]
    fn polar_default_clockwise_sweep_at_quarters() {
        // Default sweep is CW from 12 o'clock through 3, 6, 9 back to 12.
        let panel = square_panel();
        let proj = Projection::polar();
        // theta_frac=0.25 → 3 o'clock (right) at full radius.
        approx_pt(
            proj.project_to_panel_px(panel, &[0.25, 1.0]),
            (400.0, 200.0),
            1e-9,
            "3 o'clock",
        );
        // theta_frac=0.5 → 6 o'clock (bottom).
        approx_pt(
            proj.project_to_panel_px(panel, &[0.5, 1.0]),
            (200.0, 400.0),
            1e-9,
            "6 o'clock",
        );
        // theta_frac=0.75 → 9 o'clock (left).
        approx_pt(
            proj.project_to_panel_px(panel, &[0.75, 1.0]),
            (0.0, 200.0),
            1e-9,
            "9 o'clock",
        );
    }

    #[test]
    fn polar_non_square_panel_uses_inscribed_square() {
        // Wide panel: 600 × 300 → inscribed square is 300 × 300
        // centred at (300, 150). r=1 at 12 o'clock → (300, 0).
        let panel = Rect::new(0.0, 0.0, 600.0, 300.0);
        let proj = Projection::polar();
        approx_pt(
            proj.project_to_panel_px(panel, &[0.0, 1.0]),
            (300.0, 0.0),
            1e-9,
            "12 o'clock on wide panel",
        );
        // 3 o'clock at full radius → (300 + 150, 150) = (450, 150).
        approx_pt(
            proj.project_to_panel_px(panel, &[0.25, 1.0]),
            (450.0, 150.0),
            1e-9,
            "3 o'clock on wide panel",
        );
    }

    #[test]
    fn polar_inner_radius_frac_offsets_origin() {
        // Gauge: theta_start = π (9 o'clock), theta_end = 0 (3 o'clock).
        // bbox = (-1, 0, 1, 1) → aspect 2:1. On a 400×400 panel
        // (aspect 1), fit-to-width gives scale = 200, scaled-bbox =
        // 400×200, vertically centred (bbox_y0_px = 100). Polar
        // centre (math 0,0) lives at bottom of bbox = panel.y0 + 300.
        // Inner radius (frac 0.4) = 80 px.
        let panel = square_panel();
        let proj = Projection::gauge();
        let pt = proj.project_to_panel_px(panel, &[0.0, 0.0]);
        // theta_frac=0 → 9 o'clock at inner radius → (200 - 80, 300).
        approx_pt(pt, (120.0, 300.0), 1e-9, "gauge inner @ 9 o'clock");
        // r=1 → full radius along 9 o'clock spoke → (0, 300).
        let pt = proj.project_to_panel_px(panel, &[0.0, 1.0]);
        approx_pt(pt, (0.0, 300.0), 1e-9, "gauge outer @ 9 o'clock");
    }

    #[test]
    fn polar_gauge_partial_arc_endpoints() {
        // Gauge on 400×400 panel: bbox-aware geometry centres the
        // half-disk so it spans the bbox's full width and height.
        // Centre lands at (200, 300); r_outer = 200.
        let panel = square_panel();
        let proj = Projection::gauge();
        // theta_frac=0 → 9 o'clock at full radius → (0, 300).
        approx_pt(
            proj.project_to_panel_px(panel, &[0.0, 1.0]),
            (0.0, 300.0),
            1e-9,
            "gauge start (9 o'clock)",
        );
        // theta_frac=1 → 3 o'clock at full radius → (400, 300).
        approx_pt(
            proj.project_to_panel_px(panel, &[1.0, 1.0]),
            (400.0, 300.0),
            1e-9,
            "gauge end (3 o'clock)",
        );
        // theta_frac=0.5 → 12 o'clock = top of bbox → (200, 100).
        approx_pt(
            proj.project_to_panel_px(panel, &[0.5, 1.0]),
            (200.0, 100.0),
            1e-9,
            "gauge middle (12 o'clock)",
        );
    }

    #[test]
    fn unwrap_closed_ring_crosses_the_seam_the_short_way() {
        // A ring hugging the perimeter across the seam: the raw
        // thetas jump 0.95 → 0.05, which a spline would interpolate
        // backwards through the interior. Unwrapped, the lap walks
        // 0.9 → 1.15 and the closing edge (1.15 → 0.9, a quarter
        // turn back) is short too.
        let projection = Projection::polar();
        let mut ring = vec![
            Point::new(0.90, 0.8),
            Point::new(0.95, 0.8),
            Point::new(0.05, 0.8),
            Point::new(0.15, 0.8),
        ];
        projection.unwrap_closed_ring(&mut ring);
        let thetas: Vec<f64> = ring.iter().map(|p| p.x).collect();
        approx(thetas[0], 0.90, "first vertex stays");
        approx(thetas[1], 0.95, "second vertex stays");
        approx(thetas[2], 1.05, "third vertex crosses the seam");
        approx(thetas[3], 1.15, "fourth vertex crosses the seam");
        let closing = (thetas[0] - thetas[3]).abs();
        assert!(closing < 0.5, "closing edge is short: {closing}");
    }

    #[test]
    fn unwrap_closed_ring_leaves_a_full_turn_ring_alone() {
        // A ring winding the whole circle has no single-theta-per-
        // vertex assignment with every edge short; leave it as stated.
        let projection = Projection::polar();
        let mut ring = vec![
            Point::new(0.0, 0.8),
            Point::new(0.3, 0.8),
            Point::new(0.6, 0.8),
            Point::new(0.9, 0.8),
        ];
        projection.unwrap_closed_ring(&mut ring);
        for (i, p) in ring.iter().enumerate() {
            approx(p.x, [0.0, 0.3, 0.6, 0.9][i], "full-turn ring unchanged");
        }
    }

    #[test]
    fn polar_full_circle_bounding_box_is_unit_square() {
        let (mn_x, mn_y, mx_x, mx_y) = PolarProjection::full_circle().bounding_box_units();
        approx_pt((mn_x, mn_y), (-1.0, -1.0), 1e-9, "full-circle min");
        approx_pt((mx_x, mx_y), (1.0, 1.0), 1e-9, "full-circle max");
    }

    #[test]
    fn polar_gauge_bounding_box_is_top_half() {
        // theta_start = π, theta_end = 0, inner_radius_frac = 0.4.
        // Sweep covers angles 0 ≤ θ ≤ π → x ∈ [-1, 1], y ∈ [0, 1].
        let (mn_x, mn_y, mx_x, mx_y) = PolarProjection::gauge().bounding_box_units();
        approx_pt((mn_x, mn_y), (-1.0, 0.0), 1e-9, "gauge min");
        approx_pt((mx_x, mx_y), (1.0, 1.0), 1e-9, "gauge max");
    }

    #[test]
    fn polar_quarter_pie_bounding_box() {
        // theta_start = 0, theta_end = π/2 (first quadrant), filled
        // pie (no inner radius). Sweep includes angles in [0, π/2]
        // and the origin → x ∈ [0, 1], y ∈ [0, 1].
        let pie = PolarProjection::full_circle().theta_range(0.0, std::f64::consts::FRAC_PI_2);
        let (mn_x, mn_y, mx_x, mx_y) = pie.bounding_box_units();
        approx_pt((mn_x, mn_y), (0.0, 0.0), 1e-9, "quarter-pie min");
        approx_pt((mx_x, mx_y), (1.0, 1.0), 1e-9, "quarter-pie max");
    }

    #[test]
    fn polar_gauge_uses_full_panel_width_on_tall_panel() {
        // 200×400 panel: panel aspect 0.5, gauge bbox aspect 2.
        // Bbox > panel → fit to width: scale = 100, scaled bbox 200×100.
        // Vertically centred at y_mid_px = 150.
        let panel = Rect::new(0.0, 0.0, 200.0, 400.0);
        let proj = Projection::gauge();
        // 9 o'clock at full radius → (0, 250).
        approx_pt(
            proj.project_to_panel_px(panel, &[0.0, 1.0]),
            (0.0, 250.0),
            1e-9,
            "gauge 9 o'clock on tall panel",
        );
        // 3 o'clock at full radius → (200, 250).
        approx_pt(
            proj.project_to_panel_px(panel, &[1.0, 1.0]),
            (200.0, 250.0),
            1e-9,
            "gauge 3 o'clock on tall panel",
        );
    }

    #[test]
    fn polar_interpolate_segment_radial_line_emits_nothing() {
        // Same theta, different radius → straight pixel-space line.
        let panel = square_panel();
        let proj = Projection::polar();
        let mut out = Vec::new();
        proj.interpolate_segment(panel, &[0.25, 0.0], &[0.25, 1.0], &mut out);
        assert!(out.is_empty(), "expected no interior points: {out:?}");
    }

    #[test]
    fn polar_interpolate_segment_arc_emits_samples() {
        // Quarter-arc at full radius. Angular cap (1.5°/step) is the
        // binding criterion here: π/2 ÷ π/120 = 60 steps → 59
        // interior samples.
        let panel = square_panel();
        let proj = Projection::polar();
        let mut out = Vec::new();
        proj.interpolate_segment(panel, &[0.0, 1.0], &[0.25, 1.0], &mut out);
        assert!(
            out.len() >= 50,
            "expected ≥50 interior samples, got {}",
            out.len()
        );
        assert!(out.len() < 80, "too many samples: {}", out.len());
        // All samples should sit on the unit-radius circle centred at
        // (200, 200) — within chord-error tolerance.
        for (px, py) in &out {
            let d = ((*px - 200.0).powi(2) + (*py - 200.0).powi(2)).sqrt();
            assert!(
                (d - 200.0).abs() < 1.0,
                "sample {:?} not on circle (d={d})",
                (px, py)
            );
        }
    }

    #[test]
    fn cartesian_interpolate_segment_with_t_is_noop() {
        let panel = panel_400_300();
        let mut out: Vec<InteriorSample> = Vec::new();
        Projection::Cartesian.interpolate_segment_with_t(panel, &[0.0, 0.0], &[1.0, 1.0], &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn polar_interpolate_segment_with_t_yields_evenly_spaced_t() {
        // Quarter-arc at full radius. Interior samples should have
        // their `t` strictly increasing in (0, 1).
        let panel = square_panel();
        let proj = Projection::polar();
        let mut out: Vec<InteriorSample> = Vec::new();
        proj.interpolate_segment_with_t(panel, &[0.0, 1.0], &[0.25, 1.0], &mut out);
        assert!(!out.is_empty());
        // First sample's t > 0; last sample's t < 1.
        assert!(out.first().unwrap().t > 0.0);
        assert!(out.last().unwrap().t < 1.0);
        // Monotonic.
        for w in out.windows(2) {
            assert!(w[1].t > w[0].t, "t not monotonic: {:?}", out);
        }
        // Position matches `project_frac(t)` at each step.
        if let Projection::Polar(p) = &proj {
            for s in &out {
                let theta_frac = 0.0 + s.t * (0.25 - 0.0);
                let r_frac = 1.0;
                let (px, py) = p.project_frac(panel, theta_frac, r_frac);
                approx_pt((s.px, s.py), (px, py), 1e-9, "sample position");
            }
        }
    }

    #[test]
    fn polar_interpolate_segment_and_with_t_agree_on_positions() {
        // The two variants must emit the same interior pixel
        // positions — only the second one additionally yields t.
        let panel = square_panel();
        let proj = Projection::polar();
        let mut a: Vec<(f64, f64)> = Vec::new();
        let mut b: Vec<InteriorSample> = Vec::new();
        proj.interpolate_segment(panel, &[0.0, 1.0], &[0.25, 1.0], &mut a);
        proj.interpolate_segment_with_t(panel, &[0.0, 1.0], &[0.25, 1.0], &mut b);
        assert_eq!(a.len(), b.len());
        for (ap, bs) in a.iter().zip(b.iter()) {
            approx_pt(*ap, (bs.px, bs.py), 1e-9, "agree");
        }
    }

    // ── Ring closure across the theta seam ──

    #[test]
    fn radar_closing_edge_hops_the_seam_instead_of_retracing() {
        // 5-category radar: a ring's closing edge runs from the last
        // category (frac 0.9) back to the first (0.1). Those two are
        // adjacent across the seam, so closure is one straight chord
        // with no spoke crossings.
        let panel = square_panel();
        let proj = Projection::radar(5);
        let mut closing = Vec::new();
        proj.interpolate_closing_segment(panel, &[0.9, 1.0], &[0.1, 1.0], &mut closing);
        assert!(
            closing.is_empty(),
            "closing edge should cross no spokes: {closing:?}"
        );
        // The same endpoints as an ordinary edge keep walking the
        // direct way, bending at each spoke in between.
        let mut direct = Vec::new();
        proj.interpolate_segment(panel, &[0.9, 1.0], &[0.1, 1.0], &mut direct);
        assert_eq!(direct.len(), 3);
    }

    #[test]
    fn radar_closing_edge_bends_at_a_spoke_beyond_the_seam() {
        // Breaks laid out so the seam itself carries a spoke: the
        // closing edge 0.9 → 0.1 crosses frac 0.0 ≡ 1.0 halfway.
        let panel = square_panel();
        let proj = Projection::Polar(
            PolarProjection::full_circle()
                .edges(PolarEdgeStyle::Chord)
                .theta_breaks([0.0, 0.2, 0.4, 0.6, 0.8]),
        );
        let mut out = Vec::new();
        proj.interpolate_closing_segment_with_t(panel, &[0.9, 1.0], &[0.1, 1.0], &mut out);
        assert_eq!(out.len(), 1, "expected the seam spoke only: {out:?}");
        assert!((out[0].t - 0.5).abs() < 1e-9);
        let p = proj.as_polar().expect("polar");
        approx_pt(
            (out[0].px, out[0].py),
            p.project_frac(panel, 0.0, 1.0),
            1e-9,
            "seam spoke position",
        );
    }

    #[test]
    fn geodesic_closing_edge_takes_the_short_arc_across_the_seam() {
        let panel = square_panel();
        let proj = Projection::polar();
        let mut closing = Vec::new();
        let mut direct = Vec::new();
        proj.interpolate_closing_segment(panel, &[0.9, 1.0], &[0.1, 1.0], &mut closing);
        proj.interpolate_segment(panel, &[0.9, 1.0], &[0.1, 1.0], &mut direct);
        assert!(
            closing.len() < direct.len(),
            "short arc should need fewer samples: closing={} direct={}",
            closing.len(),
            direct.len()
        );
        assert!(!closing.is_empty(), "the short arc still needs samples");
        // The seam sits at 12 o'clock, so every sample on the short
        // arc stays in the panel's upper half.
        let cy = 0.5 * (panel.y0 + panel.y1);
        for (px, py) in &closing {
            assert!(*py < cy, "sample {px},{py} left the upper half");
        }
    }

    #[test]
    fn closing_edge_within_half_the_domain_does_not_wrap() {
        // 0.5 → 0.1 is already the short way round; closure behaves
        // exactly like an ordinary edge and bends at the 0.3 spoke.
        let panel = square_panel();
        let proj = Projection::radar(5);
        let mut closing = Vec::new();
        let mut direct = Vec::new();
        proj.interpolate_closing_segment(panel, &[0.5, 1.0], &[0.1, 1.0], &mut closing);
        proj.interpolate_segment(panel, &[0.5, 1.0], &[0.1, 1.0], &mut direct);
        assert_eq!(closing.len(), 1);
        assert_eq!(closing, direct);
    }

    #[test]
    fn partial_arc_closing_edge_matches_the_plain_segment() {
        // A gauge sweeps half a turn: two free ends, no seam, nothing
        // to wrap around.
        let panel = square_panel();
        let proj = Projection::gauge();
        let mut closing = Vec::new();
        let mut direct = Vec::new();
        proj.interpolate_closing_segment(panel, &[0.9, 1.0], &[0.1, 0.5], &mut closing);
        proj.interpolate_segment(panel, &[0.9, 1.0], &[0.1, 0.5], &mut direct);
        assert!(!direct.is_empty());
        assert_eq!(closing, direct);
    }

    #[test]
    fn full_domain_ordinary_edge_sweeps_the_whole_circle() {
        // Only ring closure may cross the seam — an edge the data
        // states spans the whole theta domain (a bar covering every
        // category) keeps sweeping the whole circle.
        let panel = square_panel();
        let proj = Projection::polar();
        let mut out = Vec::new();
        proj.interpolate_segment(panel, &[0.0, 1.0], &[1.0, 1.0], &mut out);
        assert!(
            out.len() > 100,
            "full sweep should densify heavily: {}",
            out.len()
        );
    }

    #[test]
    fn cartesian_closing_edge_is_a_no_op() {
        let mut out = Vec::new();
        Projection::Cartesian.interpolate_closing_segment(
            square_panel(),
            &[0.9, 1.0],
            &[0.1, 0.0],
            &mut out,
        );
        assert!(out.is_empty());
    }

    // ── Multi-turn fractions on a cyclic domain ──

    #[test]
    fn chord_position_repeats_every_turn() {
        // Frac 1.2 is the same physical position as 0.2, and stays on
        // the polygon rather than extrapolating past its wrap edge.
        let p = match Projection::radar(12) {
            Projection::Polar(p) => p,
            _ => panic!("expected Polar"),
        };
        for f in [0.2f64, 0.9583, 1.0] {
            approx_pt(
                p.unit_position(f + 1.0),
                p.unit_position(f),
                1e-12,
                "one turn later",
            );
            approx_pt(
                p.unit_position(f + 3.0),
                p.unit_position(f),
                1e-12,
                "three turns later",
            );
        }
        // On the polygon means inside the unit circle.
        for f in [1.2f64, 1.5, 4.05, -0.3] {
            let (ux, uy) = p.unit_position(f);
            assert!(
                (ux * ux + uy * uy).sqrt() <= 1.0 + 1e-9,
                "frac {f} landed off the polygon: ({ux}, {uy})"
            );
        }
    }

    #[test]
    fn chord_segment_bends_at_spokes_on_a_later_turn() {
        // A spiral's fifth year runs frac 3.95 → 4.05, crossing the
        // last spoke of one turn and the first of the next.
        let panel = square_panel();
        let proj = Projection::radar(12);
        let mut out = Vec::new();
        proj.interpolate_segment_with_t(panel, &[3.95, 0.6], &[4.05, 0.6], &mut out);
        assert_eq!(out.len(), 2, "expected two spoke crossings: {out:?}");
        let p = proj.as_polar().expect("polar");
        approx_pt(
            (out[0].px, out[0].py),
            p.project_frac(panel, 23.0 / 24.0, 0.6),
            1e-6,
            "last spoke of turn 3",
        );
        approx_pt(
            (out[1].px, out[1].py),
            p.project_frac(panel, 1.0 / 24.0, 0.6),
            1e-6,
            "first spoke of turn 4",
        );
    }

    #[test]
    fn chord_segment_spanning_absurdly_many_turns_stays_bounded() {
        // Work must not scale with the span — beyond the turn cap the
        // segment falls back to the breaks' stated positions.
        let panel = square_panel();
        let proj = Projection::radar(12);
        let mut out = Vec::new();
        proj.interpolate_segment(panel, &[0.0, 1.0], &[1.0e6, 1.0], &mut out);
        assert!(out.len() <= 12, "unbounded crossings: {}", out.len());
    }

    // ── Radar (Polar with Chord edge style) ──

    #[test]
    fn radar_is_still_non_linear() {
        // A polyline crossing one or more category breaks bends at
        // each break — that's a non-linearity in pixel space, even
        // though each *between-break* segment is a straight chord.
        assert!(!Projection::radar(6).is_linear());
    }

    #[test]
    fn radar_interpolate_segment_emits_one_sample_per_break_crossing() {
        // 6-category radar with band-centre breaks at
        // [1/12, 3/12, 5/12, 7/12, 9/12, 11/12]. A segment from
        // 0.05 → 0.45 crosses 1/12 (≈0.0833) and 3/12 (0.25) and
        // 5/12 (≈0.4167) → expect 3 interior samples.
        let panel = square_panel();
        let proj = Projection::radar(6);
        let mut out = Vec::new();
        proj.interpolate_segment_with_t(panel, &[0.05, 0.5], &[0.45, 0.5], &mut out);
        assert_eq!(out.len(), 3, "expected 3 break crossings: {out:?}");
        // Crossings at t = (break - 0.05) / (0.45 - 0.05).
        let span = 0.45 - 0.05;
        let t0_expected = (1.0 / 12.0 - 0.05) / span;
        let t1_expected = (3.0 / 12.0 - 0.05) / span;
        let t2_expected = (5.0 / 12.0 - 0.05) / span;
        assert!((out[0].t - t0_expected).abs() < 1e-9);
        assert!((out[1].t - t1_expected).abs() < 1e-9);
        assert!((out[2].t - t2_expected).abs() < 1e-9);
    }

    #[test]
    fn radar_segment_inside_one_break_span_emits_nothing() {
        // Segment entirely between two adjacent band-centre breaks
        // → straight chord, no bend, no interior samples.
        let panel = square_panel();
        let proj = Projection::radar(6);
        let mut out = Vec::new();
        // From t=0.10 to t=0.20 — both in the (1/12, 3/12) span.
        proj.interpolate_segment(panel, &[0.10, 0.3], &[0.20, 0.7], &mut out);
        assert!(out.is_empty(), "expected no break crossings: {out:?}");
    }

    #[test]
    fn radar_segment_with_no_configured_breaks_emits_nothing() {
        // Degenerate radar (no theta breaks) → naïve chord, no
        // break-awareness — even though the projection is still
        // chord-style.
        let panel = square_panel();
        let radar_no_breaks =
            Projection::Polar(PolarProjection::full_circle().edges(PolarEdgeStyle::Chord));
        let mut out = Vec::new();
        radar_no_breaks.interpolate_segment(panel, &[0.0, 1.0], &[0.5, 1.0], &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn radar_point_projection_matches_polar_at_same_angle_and_radius() {
        // The point-to-pixel math is identical between Geodesic and
        // Chord — only the edge interpretation differs.
        let panel = square_panel();
        let radar_cw =
            Projection::Polar(PolarProjection::full_circle().edges(PolarEdgeStyle::Chord));
        let polar = Projection::polar();
        for (theta_frac, r_frac) in [(0.0, 1.0), (0.25, 1.0), (0.5, 0.5), (0.75, 0.0)] {
            let a = polar.project_to_panel_px(panel, &[theta_frac, r_frac]);
            let b = radar_cw.project_to_panel_px(panel, &[theta_frac, r_frac]);
            approx_pt(a, b, 1e-9, "polar vs radar (cw)");
        }
    }

    #[test]
    fn radar_chrome_strategy_is_inside_panel() {
        assert_eq!(
            Projection::radar(6).chrome_strategy(),
            ChromeStrategy::InsidePanel
        );
    }

    #[test]
    fn radar_default_has_n_band_centre_break_fracs() {
        if let Projection::Polar(p) = Projection::radar(6) {
            assert_eq!(p.theta_break_fracs().len(), 6);
            // Band centres: (i + 0.5) / N for i in 0..N — matches
            // `scale::discrete(N entries).map(entry_i)`.
            for (i, frac) in p.theta_break_fracs().iter().enumerate() {
                assert!((frac - (i as f64 + 0.5) / 6.0).abs() < 1e-9);
            }
        } else {
            panic!("expected Polar");
        }
    }

    // ── Builder normalisation ──

    #[test]
    fn theta_breaks_builder_sorts_and_drops_non_finite() {
        let p = PolarProjection::full_circle().theta_breaks([0.8, f64::NAN, 0.2, 0.5, 0.1]);
        assert_eq!(p.theta_break_fracs(), &[0.1, 0.2, 0.5, 0.8]);
    }

    #[test]
    fn inner_radius_builder_clamps_below_one() {
        assert_eq!(
            PolarProjection::full_circle()
                .inner_radius(-2.0)
                .inner_radius_frac(),
            0.0
        );
        assert_eq!(
            PolarProjection::full_circle()
                .inner_radius(f64::NAN)
                .inner_radius_frac(),
            0.0
        );
        let hot = PolarProjection::full_circle().inner_radius(7.0);
        assert!(hot.inner_radius_frac() < 1.0);
        assert!(hot.inner_radius_frac() > 0.999);
    }

    #[test]
    fn outer_radius_builder_clamps_to_the_unit_interval() {
        assert_eq!(
            PolarProjection::full_circle()
                .outer_radius(3.0)
                .outer_radius_frac(),
            1.0
        );
        assert_eq!(
            PolarProjection::full_circle()
                .outer_radius(-1.0)
                .outer_radius_frac(),
            0.0
        );
        assert_eq!(
            PolarProjection::full_circle()
                .outer_radius(0.45)
                .outer_radius_frac(),
            0.45
        );
    }

    #[test]
    fn theta_range_builder_ignores_non_finite_endpoints() {
        let base = PolarProjection::full_circle();
        let p = base.clone().theta_range(f64::INFINITY, 0.0);
        assert_eq!(p.theta_start(), base.theta_start());
        assert_eq!(p.theta_end(), base.theta_end());
    }

    #[test]
    fn unsorted_breaks_still_draw_a_convex_polygon() {
        // The sort in `theta_breaks` is what stops a shuffled input
        // from producing a self-crossing ring: every unit position
        // stays on the polygon inscribed in the unit circle.
        let shuffled = PolarProjection::full_circle()
            .edges(PolarEdgeStyle::Chord)
            .theta_breaks([0.75, 0.0, 0.5, 0.25]);
        for i in 0..40 {
            let frac = i as f64 / 40.0;
            let (ux, uy) = shuffled.unit_position(frac);
            let r = (ux * ux + uy * uy).sqrt();
            assert!(r <= 1.0 + 1e-9, "frac {frac} landed off the polygon");
            assert!(r > 0.5, "frac {frac} collapsed toward the centre (r={r})");
        }
    }

    #[test]
    fn polar_interpolate_segment_chord_dominates_at_huge_panel() {
        // On a large panel the chord-error criterion dominates over
        // the angular cap. In that regime sample count scales with r.
        let panel = Rect::new(0.0, 0.0, 8000.0, 8000.0);
        let proj = Projection::polar();
        let mut small_r = Vec::new();
        let mut large_r = Vec::new();
        // Quarter-arc at r=0.1 (≈ 400 px) vs r=1.0 (≈ 4000 px).
        proj.interpolate_segment(panel, &[0.0, 0.1], &[0.25, 0.1], &mut small_r);
        proj.interpolate_segment(panel, &[0.0, 1.0], &[0.25, 1.0], &mut large_r);
        assert!(
            small_r.len() < large_r.len(),
            "expected fewer samples at smaller r: small_r={} large_r={}",
            small_r.len(),
            large_r.len()
        );
    }

    // ─── Ternary ────────────────────────────────────────────────────

    #[test]
    fn ternary_consume_channels_and_arity() {
        let t = Projection::ternary();
        assert_eq!(t.consume_channels(), &["x", "y", "z"]);
        assert_eq!(t.arity(), 3);
        assert_eq!(Projection::Cartesian.arity(), 2);
        assert_eq!(t.chrome_strategy(), ChromeStrategy::InsidePanel);
        // Barycentric straight lines stay straight — no densification.
        assert!(t.is_linear());
    }

    #[test]
    fn ternary_vertices_land_on_the_triangle_corners() {
        let panel = panel_400_300();
        let t = Projection::ternary();
        let tern = t.as_ternary().unwrap();
        let [va, vb, vc] = tern.vertices(panel);
        for (weights, corner, name) in [
            ([1.0, 0.0, 0.0], va, "apex"),
            ([0.0, 1.0, 0.0], vb, "bottom-left"),
            ([0.0, 0.0, 1.0], vc, "bottom-right"),
        ] {
            let (px, py) = t.project_to_panel_px(panel, &weights);
            approx(px, corner.x, name);
            approx(py, corner.y, name);
        }
    }

    #[test]
    fn ternary_centroid_is_the_triangle_centre() {
        let panel = panel_400_300();
        let t = Projection::ternary();
        let tern = t.as_ternary().unwrap();
        let [va, vb, vc] = tern.vertices(panel);
        let (px, py) = t.project_to_panel_px(panel, &[1.0 / 3.0, 1.0 / 3.0, 1.0 / 3.0]);
        approx(px, (va.x + vb.x + vc.x) / 3.0, "x");
        approx(py, (va.y + vb.y + vc.y) / 3.0, "y");
    }

    #[test]
    fn ternary_normalises_unnormalised_weights() {
        // (20, 30, 50) and (0.2, 0.3, 0.5) are the same composition.
        let panel = panel_400_300();
        let t = Projection::ternary();
        let (px_a, py_a) = t.project_to_panel_px(panel, &[20.0, 30.0, 50.0]);
        let (px_b, py_b) = t.project_to_panel_px(panel, &[0.2, 0.3, 0.5]);
        approx(px_a, px_b, "x");
        approx(py_a, py_b, "y");
    }

    #[test]
    fn ternary_zero_sum_has_no_position() {
        let panel = panel_400_300();
        let t = Projection::ternary();
        let (px, py) = t.project_to_panel_px(panel, &[0.0, 0.0, 0.0]);
        assert!(!px.is_finite() && !py.is_finite());
    }

    #[test]
    fn normalize_domain_rescales_ternary_triples() {
        let t = Projection::ternary();
        let mut frac = [20.0, 30.0, 50.0];
        t.normalize_domain(&mut frac);
        approx(frac[0], 0.2, "a");
        approx(frac[1], 0.3, "b");
        approx(frac[2], 0.5, "c");
        // Idempotent: an already-normalised triple is unchanged.
        let mut again = frac;
        t.normalize_domain(&mut again);
        approx(again[0], frac[0], "a");
        approx(again[1], frac[1], "b");
        approx(again[2], frac[2], "c");
        // A zero (or negative, or non-finite) sum has no barycentric
        // position: the whole triple goes NaN so the row drops.
        let mut bad = [0.0, 0.0, 0.0];
        t.normalize_domain(&mut bad);
        assert!(bad.iter().all(|f| f.is_nan()));
    }

    #[test]
    fn normalize_domain_is_a_no_op_for_two_channel_projections() {
        for proj in [Projection::Cartesian, Projection::polar()] {
            let mut frac = [0.2, 0.3, 0.5];
            proj.normalize_domain(&mut frac);
            assert_eq!(frac, [0.2, 0.3, 0.5]);
        }
    }

    #[test]
    fn complete_domain_recovers_the_third_weight() {
        let t = Projection::ternary();
        approx(t.complete_domain(0.2, 0.3), 0.5, "z");
        for proj in [Projection::Cartesian, Projection::polar()] {
            assert_eq!(proj.complete_domain(0.2, 0.3), 0.0);
        }
    }

    #[test]
    fn ternary_missing_third_channel_sits_on_the_ab_edge() {
        // A two-channel caller's point at (a, b) lands where z = 0:
        // the edge between the apex and bottom-left vertices.
        let panel = panel_400_300();
        let t = Projection::ternary();
        let tern = t.as_ternary().unwrap();
        let [va, vb, _] = tern.vertices(panel);
        let (px, py) = t.project_to_panel_px(panel, &[0.25, 0.75]);
        approx(px, 0.25 * va.x + 0.75 * vb.x, "x");
        approx(py, 0.25 * va.y + 0.75 * vb.y, "y");
    }

    #[test]
    fn ternary_triangle_is_equilateral_and_centred() {
        let panel = panel_400_300();
        let t = Projection::ternary();
        let [va, vb, vc] = t.as_ternary().unwrap().vertices(panel);
        let ab = va.distance(vb);
        let bc = vb.distance(vc);
        let ca = vc.distance(va);
        approx(ab, bc, "ab = bc");
        approx(bc, ca, "bc = ca");
        // Centred horizontally in the panel.
        approx(va.x, (panel.x0 + panel.x1) * 0.5, "apex x");
    }

    #[test]
    fn ternary_custom_channel_names_flow_to_consume_channels() {
        let t = Projection::Ternary(TernaryProjection::new().channels("sand", "silt", "clay"));
        assert_eq!(t.consume_channels(), &["sand", "silt", "clay"]);
    }
}
