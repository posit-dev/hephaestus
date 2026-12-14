//! A hand-drawn look, in the spirit of rough.js.
//!
//! [`Sketch`] is a [`SceneMutator`] that makes strokes and fills look drawn
//! by hand: every stroke is emitted several times with its vertices nudged
//! by seeded noise and a slight bow along each segment, and a fill can be
//! replaced by hachure — lines trimmed against the jittered outline, their
//! ends mostly stopping at or just short of it and occasionally straying
//! past, the way a hand overshoots. The lines draw separately (the
//! rough.js default) or connect into one continuous pen path zigzagging
//! across the shape ([`SketchFill::connected`]), and a second layer at a
//! right angle weaves cross-hatch. A simplification tolerance decimates
//! densely sampled paths before jittering and renders them as a
//! Catmull–Rom spline — breaking at true corners — so a wobble stays
//! smooth rather than turning fuzzy or angular. Text, images and meshes
//! pass through untouched — hand-drawn data, readable labels.
//!
//! All configuration distances are in **points**, resolved against the
//! frame's px-per-point scale, so the look does not change with dpi. The
//! noise is deterministic: a stable draw sequence renders bit-identical
//! frames, which is what keeps interactive redraws from shimmering.
//! Inserting or removing ops shifts the noise of the ops that follow.

use crate::brush::Brush;
use crate::color::Color;
use crate::geometry::{flatten, Affine, Point, Vec2};
use crate::path::{bounding_box, FillRule, Path, PathEl};
use crate::pick::PickId;
use crate::scene::SceneBuilder;
use crate::stroke::Stroke;

use super::mutate::SceneMutator;

/// Curve-flattening tolerance for the jitter walk, in path coordinates.
/// Finer than this is invisible once the vertices are displaced anyway.
const FLATTEN_TOLERANCE: f64 = 0.1;

/// How a [`Sketch`] paints a filled shape.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum SketchFill {
    /// Fill the jittered outline with the original brush.
    #[default]
    Solid,
    /// Replace the fill with jittered hachure lines clipped to the
    /// jittered outline — the signature rough.js fill.
    Hachure {
        /// Line direction, in degrees counter-clockwise from +x (y-down
        /// screen coordinates, so negative angles slope up to the right).
        angle_deg: f64,
        /// Distance between adjacent hachure lines, in points.
        spacing: f64,
        /// Hachure stroke width, in points.
        weight: f64,
        /// Connect the lines into one continuous pen path that zigzags
        /// across the shape, rather than drawing each on its own.
        connected: bool,
    },
    /// Two hachure layers, the second at right angles to the first —
    /// a denser, woven fill.
    CrossHatch {
        /// Direction of the first layer's lines, in degrees
        /// counter-clockwise from +x; the second runs perpendicular.
        angle_deg: f64,
        /// Distance between adjacent lines within a layer, in points.
        spacing: f64,
        /// Hachure stroke width, in points.
        weight: f64,
        /// Connect each layer's lines into one continuous pen path.
        connected: bool,
    },
}

impl SketchFill {
    /// The default hachure: fine separate lines at rough.js's customary
    /// angle.
    pub fn hachure() -> Self {
        Self::Hachure {
            angle_deg: -41.0,
            spacing: 4.0,
            weight: 1.0,
            connected: false,
        }
    }

    /// The default cross-hatch: the hachure woven with its perpendicular.
    pub fn cross_hatch() -> Self {
        Self::CrossHatch {
            angle_deg: -41.0,
            spacing: 4.0,
            weight: 1.0,
            connected: false,
        }
    }

    /// Set whether the hatch lines connect into one continuous pen path
    /// zigzagging across the shape (`true`), or draw as separate lines
    /// (`false`, the rough.js default).
    pub fn connected(mut self, on: bool) -> Self {
        match &mut self {
            SketchFill::Hachure { connected, .. } | SketchFill::CrossHatch { connected, .. } => {
                *connected = on
            }
            SketchFill::Solid => {}
        }
        self
    }

    /// Set the distance between adjacent hatch lines, in points.
    pub fn spacing(mut self, spacing: f64) -> Self {
        match &mut self {
            SketchFill::Hachure { spacing: s, .. } | SketchFill::CrossHatch { spacing: s, .. } => {
                *s = spacing
            }
            SketchFill::Solid => {}
        }
        self
    }

    /// Set the hatch line direction, in degrees counter-clockwise from
    /// +x. Cross-hatch's second layer runs perpendicular to it.
    pub fn angle(mut self, angle_deg: f64) -> Self {
        match &mut self {
            SketchFill::Hachure { angle_deg: a, .. }
            | SketchFill::CrossHatch { angle_deg: a, .. } => *a = angle_deg,
            SketchFill::Solid => {}
        }
        self
    }

    /// Set the hatch stroke width, in points.
    pub fn weight(mut self, weight: f64) -> Self {
        match &mut self {
            SketchFill::Hachure { weight: w, .. } | SketchFill::CrossHatch { weight: w, .. } => {
                *w = weight
            }
            SketchFill::Solid => {}
        }
        self
    }
}

/// A [`SceneMutator`] giving strokes and fills a hand-drawn look.
///
/// Deterministic: noise is seeded per draw op from [`Self::with_seed`]'s
/// seed plus the op's ordinal within the frame, so re-rendering an
/// unchanged drawing produces an unchanged picture.
#[derive(Debug, Clone)]
pub struct Sketch {
    seed: u64,
    roughness: f64,
    bowing: f64,
    stroke_passes: u32,
    fill: SketchFill,
    simplify: f64,
    pt_to_px: f64,
    op: u64,
}

impl Default for Sketch {
    fn default() -> Self {
        Self {
            seed: 0,
            roughness: 1.5,
            bowing: 0.75,
            stroke_passes: 2,
            fill: SketchFill::Solid,
            simplify: 0.0,
            pt_to_px: 96.0 / 72.0,
            op: 0,
        }
    }
}

impl Sketch {
    /// A sketch mutator with the default look: 1.5 pt of vertex noise, a
    /// light bow, two stroke passes, solid jittered fills.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the noise seed. Different seeds give the same drawing a
    /// different hand.
    pub fn with_seed(mut self, seed: u64) -> Self {
        self.seed = seed;
        self
    }

    /// Set the maximum vertex displacement, in points.
    pub fn with_roughness(mut self, roughness: f64) -> Self {
        self.roughness = roughness.max(0.0);
        self
    }

    /// Set how far a segment bows away from straight, in points.
    pub fn with_bowing(mut self, bowing: f64) -> Self {
        self.bowing = bowing.max(0.0);
        self
    }

    /// Set how many jittered copies each stroke is drawn with.
    pub fn with_stroke_passes(mut self, passes: u32) -> Self {
        self.stroke_passes = passes.max(1);
        self
    }

    /// Set how fills are painted.
    pub fn with_fill(mut self, fill: SketchFill) -> Self {
        self.fill = fill;
        self
    }

    /// Set the polyline decimation tolerance, in points. Vertices closer
    /// than this to the chord through their neighbours are dropped before
    /// jittering, so a densely sampled path wobbles smoothly instead of
    /// turning fuzzy — and open polylines render as a Catmull–Rom spline
    /// through the surviving vertices rather than as bowed chords. Sharp
    /// turns break the spline, so true corners stay corners. Zero keeps
    /// every vertex and every chord.
    pub fn with_simplification(mut self, tolerance: f64) -> Self {
        self.simplify = tolerance.max(0.0);
        self
    }

    /// A fresh noise stream for the next draw op. `pass` separates the
    /// streams of the several passes one op expands into.
    fn stream(&mut self, pass: u64) -> Splitmix64 {
        let stream =
            Splitmix64(self.seed ^ mix(self.op) ^ mix(pass.wrapping_mul(0x9E37_79B9_7F4A_7C15)));
        self.op += 1;
        stream
    }

    /// Flatten `path` and rebuild it with every vertex nudged by at most
    /// `roughness` (px) and every segment bowed by at most `bowing` (px).
    /// Closed rings stay closed: their shared endpoint takes one offset.
    /// With a simplification tolerance set, open polylines render as a
    /// Catmull–Rom spline through the displaced vertices instead of
    /// bowed chords — except at true corners, which break the spline so
    /// a sharp peak stays sharp.
    fn jitter(&self, rng: &mut Splitmix64, path: &Path, roughness: f64, bowing: f64) -> Path {
        let mut rings: Vec<(Vec<Point>, bool)> = Vec::new();
        flatten(path.iter(), FLATTEN_TOLERANCE, |el| match el {
            PathEl::MoveTo(p) => rings.push((vec![p], false)),
            PathEl::LineTo(p) => {
                if let Some((ring, _)) = rings.last_mut() {
                    ring.push(p);
                }
            }
            PathEl::ClosePath => {
                if let Some((_, closed)) = rings.last_mut() {
                    *closed = true;
                }
            }
            // flatten emits no curve elements.
            _ => {}
        });

        let simplify = self.simplify * self.pt_to_px;
        let mut out = Path::new();
        for (ring, closed) in rings {
            let ring = if simplify > 0.0 {
                simplify_ring(&ring, simplify)
            } else {
                ring
            };
            if ring.is_empty() {
                continue;
            }
            let n = ring.len();
            let offsets: Vec<Vec2> = ring
                .iter()
                .map(|_| Vec2::new(rng.signed(roughness), rng.signed(roughness)))
                .collect();
            let displaced: Vec<Point> = ring
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    // A closed ring's duplicated endpoint must move with
                    // its first vertex or the seam opens.
                    let j = if closed && i == n - 1 { 0 } else { i };
                    *p + offsets[j]
                })
                .collect();
            // Simplified open polylines become a spline: corners split
            // it into runs, each run interpolating its vertices.
            if simplify > 0.0 && !closed && n >= 3 {
                let corners: Vec<bool> = (0..n)
                    .map(|i| i > 0 && i < n - 1 && is_corner(ring[i - 1], ring[i], ring[i + 1]))
                    .collect();
                out.extend([PathEl::MoveTo(displaced[0])]);
                let mut run_start = 0;
                for i in 1..n {
                    if corners[i] {
                        spline_run(&mut out, &displaced[run_start..=i]);
                        run_start = i;
                    }
                }
                spline_run(&mut out, &displaced[run_start..n]);
                continue;
            }
            out.extend([PathEl::MoveTo(displaced[0])]);
            for w in displaced.windows(2) {
                let (a, b) = (w[0], w[1]);
                if bowing > 0.0 {
                    let mid = a.midpoint(b);
                    let d = b - a;
                    let len = d.hypot();
                    if len > 1e-9 {
                        let n = Vec2::new(-d.y, d.x) / len;
                        let control = mid + n * rng.signed(bowing);
                        out.extend([PathEl::QuadTo(control, b)]);
                        continue;
                    }
                }
                out.extend([PathEl::LineTo(b)]);
            }
            if closed {
                out.extend([PathEl::ClosePath]);
            }
        }
        out
    }

    /// Paint `path` as hachure lines clipped to its jittered outline —
    /// one layer per angle the fill style names. The shape's hit area
    /// survives: a transparent fill records the region while the visible
    /// lines carry no pick id of their own.
    #[allow(clippy::too_many_arguments)] // mirrors `SceneBuilder::fill`, plus the hachure spec
    fn fill_hachure(
        &mut self,
        sink: &mut dyn SceneBuilder,
        rule: FillRule,
        transform: Affine,
        brush: &Brush,
        path: &Path,
        pick_id: PickId,
        spec: SketchFill,
    ) {
        let (angles, spacing_pt, weight_pt, connected) = match spec {
            SketchFill::Hachure {
                angle_deg,
                spacing,
                weight,
                connected,
            } => (vec![angle_deg], spacing, weight, connected),
            SketchFill::CrossHatch {
                angle_deg,
                spacing,
                weight,
                connected,
            } => (
                vec![angle_deg, angle_deg + 90.0],
                spacing,
                weight,
                connected,
            ),
            SketchFill::Solid => unreachable!("fill_hachure is only called for hachure fills"),
        };
        let mut rng = self.stream(0);
        let jittered = self.jitter(
            &mut rng,
            path,
            self.roughness * self.pt_to_px,
            self.bowing * self.pt_to_px,
        );
        let hit_brush = Brush::Solid(Color::TRANSPARENT);
        sink.fill(rule, transform, &hit_brush, None, &jittered, pick_id);

        let bb = bounding_box(&jittered);
        let corners = [
            transform * Point::new(bb.x0, bb.y0),
            transform * Point::new(bb.x1, bb.y0),
            transform * Point::new(bb.x1, bb.y1),
            transform * Point::new(bb.x0, bb.y1),
        ];
        let (mut min, mut max) = (corners[0], corners[0]);
        for c in &corners[1..] {
            min = Point::new(min.x.min(c.x), min.y.min(c.y));
            max = Point::new(max.x.max(c.x), max.y.max(c.y));
        }

        let centre = min.midpoint(max);
        // Half the bbox diagonal: covers the box at any angle, both as
        // line length and as travel along the normal.
        let span = (max.x - min.x).hypot(max.y - min.y) / 2.0;
        let spacing = (spacing_pt * self.pt_to_px).max(0.5);
        let weight = weight_pt * self.pt_to_px;
        let stroke = Stroke::new(weight);

        // The jittered outline as rings, in device space — the lines are
        // generated there, so the trim has to be too.
        let mut rings: Vec<Vec<Point>> = Vec::new();
        flatten(jittered.iter(), FLATTEN_TOLERANCE, |el| match el {
            PathEl::MoveTo(p) => rings.push(vec![transform * p]),
            PathEl::LineTo(p) => {
                if let Some(ring) = rings.last_mut() {
                    ring.push(transform * p);
                }
            }
            // flatten emits no curve elements; ClosePath adds no point.
            _ => {}
        });
        let ring_refs: Vec<&[Point]> = rings.iter().map(Vec::as_slice).collect();

        // Every stroke is trimmed against the outline, so no clip layer
        // is needed and every end is a natural stroke cap. A connected
        // zigzag's return strokes are trimmed the same way: a connector
        // that would cut across a concave notch breaks the pen path at
        // the outline instead.
        let overflow = self.roughness * self.pt_to_px;

        for (layer, angle_deg) in angles.iter().enumerate() {
            let angle = angle_deg.to_radians();
            let dir = Vec2::new(angle.cos(), angle.sin());
            let normal = Vec2::new(-dir.y, dir.x);
            let mut rng = self.stream(1 + layer as u64);
            let mut hatch = Path::new();
            let mut pen: Option<Point> = None;
            let mut t = -span;
            while t <= span {
                let c = centre + normal * t;
                let line = [c - dir * span, c + dir * span];
                let segments =
                    crate::primitives::clip_polylines_to_polygon(&[line.as_slice()], &ring_refs);
                for segment in &segments {
                    let (a, b) = (segment[0], segment[segment.len() - 1]);
                    // Distort each end along the hatch direction: most
                    // stop at or just short of the outline, a few stray
                    // past it.
                    let (a, b) = if overflow > 0.0 {
                        let d = b - a;
                        let len = d.hypot();
                        if len > 1e-9 {
                            let u = d / len;
                            (
                                a - u * stray(&mut rng, overflow),
                                b + u * stray(&mut rng, overflow),
                            )
                        } else {
                            (a, b)
                        }
                    } else {
                        (a, b)
                    };
                    if !connected {
                        hatch.extend([PathEl::MoveTo(a), PathEl::LineTo(b)]);
                        continue;
                    }
                    // One continuous pen path, the way a hand hatches:
                    // enter at the endpoint furthest from the pen, so
                    // the connector is the long, visible return stroke.
                    let (start, end) = match pen {
                        Some(p) if (p - a).hypot() < (p - b).hypot() => (b, a),
                        _ => (a, b),
                    };
                    match pen {
                        None => hatch.extend([PathEl::MoveTo(start)]),
                        Some(p) => {
                            // Trim the return stroke against the outline;
                            // each surviving piece re-anchors the pen, so
                            // a concave notch splits the zigzag rather
                            // than being drawn over.
                            let pieces = crate::primitives::clip_polylines_to_polygon(
                                &[[p, start].as_slice()],
                                &ring_refs,
                            );
                            for piece in &pieces {
                                // A piece starting where the pen rests
                                // keeps it down; anything else lifts it.
                                // Above clipper2's output rounding.
                                if (piece[0] - p).hypot() > 1e-2 {
                                    hatch.extend([PathEl::MoveTo(piece[0])]);
                                }
                                hatch.extend(piece[1..].iter().map(|&q| PathEl::LineTo(q)));
                            }
                            if pieces.is_empty() {
                                hatch.extend([PathEl::MoveTo(start)]);
                            }
                        }
                    }
                    hatch.extend([PathEl::LineTo(end)]);
                    pen = Some(end);
                }
                t += spacing;
            }
            if hatch.iter().next().is_some() {
                let jittered_hatch = self.jitter(
                    &mut rng,
                    &hatch,
                    self.roughness * self.pt_to_px,
                    self.bowing * self.pt_to_px,
                );
                sink.stroke(
                    &stroke,
                    Affine::IDENTITY,
                    brush,
                    None,
                    &jittered_hatch,
                    PickId::Skip,
                );
            }
        }
    }
}

impl SceneMutator for Sketch {
    fn begin_frame(&mut self, pt_to_px: f64) {
        self.pt_to_px = pt_to_px;
        self.op = 0;
    }

    fn fill(
        &mut self,
        sink: &mut dyn SceneBuilder,
        rule: FillRule,
        transform: Affine,
        brush: &Brush,
        brush_transform: Option<Affine>,
        path: &Path,
        pick_id: PickId,
    ) {
        match self.fill {
            SketchFill::Solid => {
                let mut rng = self.stream(0);
                let jittered = self.jitter(
                    &mut rng,
                    path,
                    self.roughness * self.pt_to_px,
                    self.bowing * self.pt_to_px,
                );
                sink.fill(rule, transform, brush, brush_transform, &jittered, pick_id);
            }
            hachure @ (SketchFill::Hachure { .. } | SketchFill::CrossHatch { .. }) => {
                let _ = brush_transform;
                self.fill_hachure(sink, rule, transform, brush, path, pick_id, hachure);
            }
        }
    }

    fn stroke(
        &mut self,
        sink: &mut dyn SceneBuilder,
        stroke: &Stroke,
        transform: Affine,
        brush: &Brush,
        brush_transform: Option<Affine>,
        path: &Path,
        pick_id: PickId,
    ) {
        for pass in 0..self.stroke_passes {
            let mut rng = self.stream(pass as u64);
            let jittered = self.jitter(
                &mut rng,
                path,
                self.roughness * self.pt_to_px,
                self.bowing * self.pt_to_px,
            );
            sink.stroke(
                stroke,
                transform,
                brush,
                brush_transform,
                &jittered,
                pick_id,
            );
        }
    }
}

/// Cosine of the smallest direction change that reads as a deliberate
/// corner rather than curve or noise (~40° of turn).
const CORNER_COS: f64 = -0.766;

/// True when the polyline turns sharply at `p` — a peak or kink a
/// spline must not round away. Straight-through vertices have the back
/// and forward directions opposing (cosine near −1).
fn is_corner(prev: Point, p: Point, next: Point) -> bool {
    let back = prev - p;
    let forth = next - p;
    let (lb, lf) = (back.hypot(), forth.hypot());
    if lb < 1e-9 || lf < 1e-9 {
        return true;
    }
    back.dot(forth) / (lb * lf) > CORNER_COS
}

/// Emit one corner-free run of a simplified polyline as a Catmull–Rom
/// spline (cubics through every point, tangents from the neighbours,
/// endpoints duplicated). A two-point run is a plain line.
fn spline_run(out: &mut Path, pts: &[Point]) {
    if pts.len() < 3 {
        if let [_, b] = pts {
            out.extend([PathEl::LineTo(*b)]);
        }
        return;
    }
    for i in 0..pts.len() - 1 {
        let p0 = if i == 0 { pts[0] } else { pts[i - 1] };
        let p1 = pts[i];
        let p2 = pts[i + 1];
        let p3 = if i + 2 < pts.len() {
            pts[i + 2]
        } else {
            pts[pts.len() - 1]
        };
        let c1 = p1 + (p2 - p0) / 6.0;
        let c2 = p2 - (p3 - p1) / 6.0;
        out.extend([PathEl::CurveTo(c1, c2, p2)]);
    }
}

/// How far one hatch-line end strays from its trim point: usually a
/// shortfall of up to half `overflow`, occasionally an overshoot of up
/// to the full amount.
fn stray(rng: &mut Splitmix64, overflow: f64) -> f64 {
    if rng.unit() < 0.25 {
        rng.unit() * overflow
    } else {
        -rng.unit() * overflow * 0.5
    }
}

/// Ramer–Douglas–Peucker decimation: drop vertices within `tolerance`
/// of the chord through their surviving neighbours. Endpoints always
/// survive, so a closed ring's duplicated seam point is kept.
fn simplify_ring(points: &[Point], tolerance: f64) -> Vec<Point> {
    let n = points.len();
    if n <= 2 {
        return points.to_vec();
    }
    let mut keep = vec![false; n];
    keep[0] = true;
    keep[n - 1] = true;
    let mut stack = vec![(0usize, n - 1)];
    while let Some((lo, hi)) = stack.pop() {
        let (a, b) = (points[lo], points[hi]);
        let chord = b - a;
        let len = chord.hypot();
        let mut farthest = 0.0;
        let mut at = lo;
        for (i, p) in points.iter().enumerate().take(hi).skip(lo + 1) {
            let d = if len > 1e-9 {
                // Perpendicular distance to the chord: |chord × (p − a)| / |chord|.
                let rel = *p - a;
                (chord.x * rel.y - chord.y * rel.x).abs() / len
            } else {
                (*p - a).hypot()
            };
            if d > farthest {
                farthest = d;
                at = i;
            }
        }
        if farthest > tolerance {
            keep[at] = true;
            stack.push((lo, at));
            stack.push((at, hi));
        }
    }
    points
        .iter()
        .zip(&keep)
        .filter_map(|(p, &k)| k.then_some(*p))
        .collect()
}

// ─── splitmix64 ────────────────────────────────────────────────────────────

/// Split a u64 into another, for deriving per-op stream seeds.
fn mix(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// A splitmix64 stream — tiny, deterministic, and dependency-free, which
/// is all a visual jitter needs.
#[derive(Debug, Clone)]
struct Splitmix64(u64);

impl Splitmix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        mix(self.0)
    }

    /// Uniform in `[0, 1)`.
    fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Uniform in `[-m, m)`.
    fn signed(&mut self, m: f64) -> f64 {
        (self.unit() * 2.0 - 1.0) * m
    }
}
