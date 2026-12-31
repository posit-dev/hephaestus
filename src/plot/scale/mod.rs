//! Hephaestus's `Scale` bundle, `ScaleRegistry`, and the ggplot-style
//! free-function constructors (`scale::continuous(...)`,
//! `scale::ordinal(...)`, etc.).
//!
//! The algorithms themselves (map, breaks, band width, transform forward
//! / inverse) live in [`crate::scales`] as plain enums + free functions.
//! `Scale` is a thin bundle that holds the configured pieces and exposes
//! convenience methods that match on the enum tags and delegate.
//!
//! This file is **hephaestus-only** — `Scale`, `ScaleRegistry`, and the
//! constructors don't ship in the lift-ready scales crate. Consumers of
//! that crate roll their own bundle and call the free functions
//! directly.

pub mod constructors;
pub mod defaults;
pub use constructors::*;
pub use defaults::{effective_scales, ScaleDefaultsError};

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::color::{Color, ColorSpace};
#[cfg(test)]
use crate::scales::value::DataColumn;
use crate::scales::value::{LinetypeStep, Value};

// The scales-layer surface, re-exported so `crate::plot::scale::*`
// reaches both this bundle and the algorithms it delegates to. The
// submodules (`breaks`, `transform`, etc.) come through wholesale;
// selected free functions and types are pulled to the top level.
pub use crate::scales::{
    binned_band_width, binned_band_width_at, binned_breaks, binned_map, binned_map_break,
    break_target, breaks, chrome, continuous_breaks, continuous_breaks_with_target, continuous_map,
    continuous_minor_breaks, default_label, discrete_band_width, discrete_breaks, discrete_map,
    discrete_map_at, extended_breaks, identity_map, input, label, linear_breaks,
    linear_minor_breaks_between, log_minor_breaks, log_pretty_breaks, ordinal_map, ordinal_map_at,
    output, rel, resolve_target, scale_type, shared_precision, sqrt_breaks, symlog_breaks,
    symlog_minor_breaks, temporal_breaks, temporal_breaks_with_interval,
    temporal_breaks_with_target, temporal_minor_breaks, temporal_minor_breaks_with_interval,
    transform, transform_allowed_domain, transform_forward, transform_inverse, value,
    wrap_temporal_value, AxisSide, BreakTarget, CalendarUnit, Closed, Direction, InputRange,
    LabelSpec, LegendSide, OobPolicy, OutputRange, Placeholder, Rel, ScaleTypeKind, Template,
    TemporalInterval, TemporalUnit, Transform, TransformKind, DEFAULT_BREAK_COUNT,
};

/// One memoized [`Scale::breaks`] result: the generation and tick
/// target it was computed at, the break set, and the labels resolved
/// against that set. See the field docs on `Scale::breaks_cache`.
type BreaksMemo = (u64, usize, Vec<Value>, Vec<Option<String>>);

/// Why a bin-edge list can't describe a bin ladder.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum BinEdgeError {
    /// A ladder needs at least a lower and an upper edge.
    #[error("binned scale needs at least two bin edges, got {found}")]
    TooFew {
        /// How many edges were supplied.
        found: usize,
    },

    /// An infinite or NaN edge has no position on the ladder.
    #[error("binned scale bin edge at index {index} is not finite: {value}")]
    NotFinite {
        /// Index of the offending edge.
        index: usize,
        /// The offending value.
        value: f64,
    },

    /// Edges must strictly increase, or a row falls in two bins at once.
    #[error("binned scale bin edges must strictly increase, but edge {index} ({value}) does not exceed edge {previous_index} ({previous})")]
    NotIncreasing {
        /// Index of the edge that failed to increase.
        index: usize,
        /// The offending value.
        value: f64,
        /// Index of the edge before it.
        previous_index: usize,
        /// Value of the edge before it.
        previous: f64,
    },
}

/// Reject a bin-edge list that can't describe a bin ladder. Bin lookup
/// assumes strictly increasing finite edges; a list that violates that
/// silently misplaces rows, so it's caught where the caller sets it.
fn check_bin_edges(edges: &[f64]) -> Result<(), BinEdgeError> {
    if edges.len() < 2 {
        return Err(BinEdgeError::TooFew { found: edges.len() });
    }
    if let Some((index, &value)) = edges.iter().enumerate().find(|(_, e)| !e.is_finite()) {
        return Err(BinEdgeError::NotFinite { index, value });
    }
    for (i, w) in edges.windows(2).enumerate() {
        if w[0] >= w[1] {
            return Err(BinEdgeError::NotIncreasing {
                index: i + 1,
                value: w[1],
                previous_index: i,
                previous: w[0],
            });
        }
    }
    Ok(())
}

// ─── BreaksSpec ──────────────────────────────────────────────────────────────

/// User-supplied break specification. When set on a [`Scale`], replaces
/// the scale-type's automatic break algorithm at
/// [`Scale::breaks`]. The [`BreaksSpec::Labeled`] variant additionally
/// supplies fixed label strings that bypass the label spec.
#[derive(Clone, Debug)]
pub enum BreaksSpec {
    /// Pin exact break positions; labels still flow through the
    /// label spec / default per-variant rules.
    Explicit(Vec<Value>),
    /// Pin exact positions paired with explicit label strings. The two
    /// vectors are index-aligned and have equal length by construction
    /// (built via `unzip` in the setter). Labels here take priority
    /// over the label spec for the listed values.
    Labeled {
        /// Break positions, in input-space.
        breaks: Vec<Value>,
        /// Labels paired index-wise with [`Self::Labeled::breaks`].
        labels: Vec<String>,
    },
    /// Numeric "every N" — emit multiples of `step` across the
    /// continuous domain (`..., k * step, (k+1) * step, ...`
    /// intersected with `[min, max]`). Used by continuous numeric
    /// scales; falls back to the default algorithm on non-continuous
    /// scales.
    NumericInterval(f64),
    /// Calendar interval (e.g. every 2 weeks). Used by temporal
    /// scales; falls back to the default algorithm on non-temporal
    /// scales.
    TemporalInterval(TemporalInterval),
}

// ─── MinorBreaksSpec ─────────────────────────────────────────────────────────

/// User-supplied minor-break specification. When set on a [`Scale`],
/// replaces the scale-type's automatic minor-break algorithm at
/// [`Scale::minor_breaks`]. Minor breaks carry no labels, so there is no
/// counterpart to [`BreaksSpec::Labeled`].
#[derive(Clone, Debug)]
pub enum MinorBreaksSpec {
    /// Pin exact minor positions. An empty vector suppresses minor
    /// breaks entirely.
    Explicit(Vec<Value>),
    /// Subdivide each consecutive pair of major breaks into
    /// `n + 1` gaps, placing `n` evenly-spaced minors per interval and
    /// none on the majors themselves. `0` suppresses minor breaks.
    CountBetween(usize),
    /// Numeric "every N" — multiples of `step` across the continuous
    /// domain, minus the positions already carrying a major break.
    /// Falls back to the automatic algorithm on scales without a
    /// continuous domain.
    NumericInterval(f64),
    /// Calendar interval (e.g. weekly minors under monthly majors),
    /// minus the positions already carrying a major break. Used by
    /// temporal scales; falls back to the automatic algorithm on
    /// non-temporal scales.
    TemporalInterval(TemporalInterval),
}

// ─── Scale ───────────────────────────────────────────────────────────────────

/// A configurable value mapper. Bundles a [`ScaleTypeKind`] with optional
/// input/output ranges, a [`Transform`], and a monotonic generation
/// counter for invalidating downstream caches.
///
/// `Scale` is hephaestus's aggregate — the lift-ready `scales` crate
/// exposes only the underlying enums + free functions. The methods on
/// `Scale` (`map`, `breaks`, `band_width`, …) match-dispatch on the
/// scale type and delegate to those free functions.
pub struct Scale {
    scale_type: ScaleTypeKind,
    transform: Transform,
    input_range: Option<InputRange>,
    output_range: Option<OutputRange>,
    /// Bin edges for a [`ScaleTypeKind::Binned`] scale — strictly
    /// increasing, length ≥ 2, bin count `len() - 1`. Ignored by every
    /// other family; a binned scale without them maps everything to
    /// `Null`.
    bins: Option<Vec<f64>>,
    /// User-supplied break override, if any. `None` ⇒ use the scale
    /// type's automatic break algorithm.
    breaks_spec: Option<BreaksSpec>,
    /// User-supplied minor-break override, if any. `None` ⇒ use the
    /// scale type's automatic minor-break algorithm. Independent of
    /// [`Self::breaks_spec`]: pinned majors still get automatic minors
    /// and vice versa.
    minor_breaks_spec: Option<MinorBreaksSpec>,
    /// The space a colour output range interpolates through. Ignored by
    /// every other output type, and by discrete scales, whose palette is a
    /// one-to-one lookup with nothing to interpolate.
    color_space: ColorSpace,
    /// Which way the mapping runs across the domain. Applied to the
    /// normalised fraction / domain index, so it reverses a position
    /// axis and a palette alike. Ignored by
    /// [`ScaleTypeKind::Identity`], which normalises nothing.
    direction: Direction,
    /// The output missing data maps to: [`Value::Null`], numeric NaN,
    /// and discrete / ordinal values outside the domain. Defaults to
    /// [`Value::Null`], which renders as nothing.
    na_value: Value,
    /// What a continuous input outside the domain maps to. Defaults
    /// to [`OobPolicy::Keep`] — extrapolate, and let the panel clip
    /// own the overflow. `Censor` drops the observation (maps it to
    /// the NA value, so a position fraction goes NaN and the row
    /// disappears instead of clipping or wrapping); `Squish` clamps
    /// it to the domain edge.
    oob: OobPolicy,
    /// How major-tick density is specified: a plain count, or a
    /// desired physical spacing in pt that resolves to a count against
    /// the rendered axis extent at break time (see
    /// [`Self::breaks_for_extent`]). Defaults to
    /// [`BreakTarget::Count`]`(`[`DEFAULT_BREAK_COUNT`]`)`.
    break_target: BreakTarget,
    /// Break-label spec: a rename / suppress table plus a fallback
    /// template, re-rendered against whatever break set the scale
    /// currently produces. Empty ⇒ the default per-variant labels.
    labels: LabelSpec,
    /// Bumped on every mutation. Keys the break memo below, and is
    /// plumbed for the same job in future per-channel caches.
    generation: u64,
    /// Memoized result of the last [`Self::breaks`] call, keyed on the
    /// generation it was computed at and the tick target, plus the
    /// labels resolved against that break set. Chrome asks for the
    /// same breaks a dozen times per frame — axis measure, axis draw,
    /// gridlines, legend — and every miss re-runs a
    /// Wilkinson-extended search. Carrying the labels is what lets
    /// [`Self::format`] give a break its shared-precision rendering
    /// rather than a value-local one.
    ///
    /// A `Mutex` rather than a `RefCell` so `Scale` stays `Sync`; the
    /// lock is uncontended and far cheaper than the search it skips.
    breaks_cache: Mutex<Option<BreaksMemo>>,
    /// Lazily-built value→index map over a discrete domain, keyed on
    /// the generation it was computed at. [`ScaleTypeKind::Discrete`]
    /// and [`ScaleTypeKind::Ordinal`] map by scanning the domain for a
    /// `key_eq` match, which is O(|domain|) per row; the cache makes
    /// the steady-state lookup O(1). Same `Mutex` rationale as
    /// `breaks_cache`.
    discrete_index: Mutex<Option<(u64, std::collections::HashMap<u64, usize>)>>,
}

impl Clone for Scale {
    /// The break memo is not carried over — it's a pure function of the
    /// cloned configuration, so the clone refills it on first use.
    fn clone(&self) -> Self {
        Scale {
            scale_type: self.scale_type,
            transform: self.transform,
            input_range: self.input_range.clone(),
            output_range: self.output_range.clone(),
            bins: self.bins.clone(),
            breaks_spec: self.breaks_spec.clone(),
            minor_breaks_spec: self.minor_breaks_spec.clone(),
            color_space: self.color_space,
            direction: self.direction,
            na_value: self.na_value.clone(),
            oob: self.oob,
            break_target: self.break_target,
            labels: self.labels.clone(),
            generation: self.generation,
            breaks_cache: Mutex::new(None),
            discrete_index: Mutex::new(None),
        }
    }
}

impl Scale {
    /// Build a fresh scale of the given type. Domain and range are unset
    /// until configured via the builder methods.
    pub fn new(scale_type: ScaleTypeKind) -> Self {
        Scale {
            scale_type,
            transform: Transform::default(),
            input_range: None,
            output_range: None,
            bins: None,
            breaks_spec: None,
            minor_breaks_spec: None,
            color_space: ColorSpace::default(),
            direction: Direction::default(),
            na_value: Value::Null,
            oob: OobPolicy::Keep,
            break_target: BreakTarget::Count(DEFAULT_BREAK_COUNT),
            labels: LabelSpec::new(),
            generation: 0,
            breaks_cache: Mutex::new(None),
            discrete_index: Mutex::new(None),
        }
    }

    // ── Builders (consume self) ──

    /// Configure a continuous numeric / temporal domain.
    ///
    /// `T` is anything that converts into a [`Value`] whose `as_number()`
    /// projection yields a finite f64. That covers `f64`, `f32`, `i32`,
    /// `i64`, and the temporal newtypes ([`Date`](crate::scales::value::Date),
    /// [`DateTime`](crate::scales::value::DateTime),
    /// [`Time`](crate::scales::value::Time),
    /// [`Duration`](crate::scales::value::Duration)) — each projects to
    /// its canonical unit (days / microseconds). Non-numeric endpoints
    /// (`String`, `Bool`, `Color`, `Null`) panic at the call site since
    /// they have no continuous ordering.
    /// # Panics
    ///
    /// If either endpoint has no numeric or temporal projection —
    /// there's no continuous ordering on strings or colours. Use
    /// [`Self::try_domain_continuous`] for endpoints that come from
    /// data rather than literals, or `domain_discrete` for categories.
    pub fn domain_continuous<T>(self, min: T, max: T) -> Self
    where
        T: Into<Value>,
    {
        match self.try_domain_continuous(min, max) {
            Ok(scale) => scale,
            Err(v) => {
                panic!("domain_continuous: expected numeric or temporal endpoints, got {v:?}")
            }
        }
    }

    /// [`Self::domain_continuous`] but hands back the offending value
    /// instead of panicking.
    pub fn try_domain_continuous<T>(mut self, min: T, max: T) -> Result<Self, Value>
    where
        T: Into<Value>,
    {
        let (min, max) = (min.into(), max.into());
        let lo = min.as_number().ok_or(min)?;
        let hi = max.as_number().ok_or(max)?;
        self.input_range = Some(InputRange::Continuous { min: lo, max: hi });
        Ok(self)
    }

    /// Configure a discrete domain — explicit ordered list of input
    /// values. Used by [`ScaleTypeKind::Discrete`] and
    /// [`ScaleTypeKind::Ordinal`].
    pub fn domain_discrete(mut self, values: impl IntoIterator<Item = Value>) -> Self {
        self.input_range = Some(InputRange::Discrete(values.into_iter().collect()));
        self
    }

    /// Configure the bin edges of a [`ScaleTypeKind::Binned`] scale —
    /// strictly increasing, length ≥ 2, giving `edges.len() - 1` bins.
    /// Bins live in input space, alongside the domain: the output range
    /// stays free to carry a palette (colours, sizes, linetypes) that the
    /// bin index selects from.
    ///
    /// # Panics
    ///
    /// If the edges don't form a bin ladder: fewer than two edges, a
    /// non-finite edge, or a pair that doesn't strictly increase. Use
    /// [`Self::try_with_bins`] for edges that aren't known-good literals.
    pub fn with_bins(self, edges: impl IntoIterator<Item = f64>) -> Self {
        match self.try_with_bins(edges) {
            Ok(scale) => scale,
            Err(e) => panic!("with_bins: {e}"),
        }
    }

    /// [`Self::with_bins`] but hands back the reason instead of
    /// panicking. The path to use for edges that come from data or from
    /// a deserialized document rather than from literals.
    pub fn try_with_bins(
        mut self,
        edges: impl IntoIterator<Item = f64>,
    ) -> Result<Self, BinEdgeError> {
        let edges: Vec<f64> = edges.into_iter().collect();
        check_bin_edges(&edges)?;
        self.bins = Some(edges);
        Ok(self)
    }

    /// Configure a numeric output range (pt for absolute sizes;
    /// unitless otherwise).
    pub fn range_numbers(mut self, vs: impl IntoIterator<Item = f64>) -> Self {
        self.output_range = Some(OutputRange::Numbers(vs.into_iter().collect()));
        self
    }

    /// Configure a colour output range.
    pub fn range_colors(mut self, vs: impl IntoIterator<Item = Color>) -> Self {
        self.output_range = Some(OutputRange::Colors(vs.into_iter().collect()));
        self
    }

    /// Configure a string output range.
    pub fn range_strings(mut self, vs: impl IntoIterator<Item = Arc<str>>) -> Self {
        self.output_range = Some(OutputRange::Strings(vs.into_iter().collect()));
        self
    }

    /// Configure a linetype output range. Each entry is a
    /// [`LinetypeStep`] pattern (alternating Dash|Marker and Gap; empty =
    /// solid). Pairs naturally with the named helpers in
    /// [`crate::plot::geom::linetype`].
    pub fn range_linetypes(mut self, vs: impl IntoIterator<Item = Arc<[LinetypeStep]>>) -> Self {
        self.output_range = Some(OutputRange::Linetypes(vs.into_iter().collect()));
        self
    }

    /// Configure the scale's [`Transform`]. Currently only
    /// [`TransformKind::Identity`] is implemented.
    pub fn with_transform(mut self, t: TransformKind) -> Self {
        self.transform = Transform::of(t);
        self
    }

    /// Configure the space a colour output range interpolates through.
    /// Defaults to [`ColorSpace::Oklab`], so a two-stop ramp reads as an
    /// even perceptual progression rather than dipping dark through the
    /// middle.
    pub fn with_color_space(mut self, space: ColorSpace) -> Self {
        self.color_space = space;
        self
    }

    /// Configure which way the mapping runs across the domain.
    ///
    /// [`Direction::Reversed`] mirrors the normalised fraction (or the
    /// domain index) before the output range is consulted: a position
    /// scale's axis runs backwards, and a material scale walks its
    /// palette from the far end. The domain itself keeps its natural
    /// order, so [`Self::breaks`] returns the same tick values either
    /// way — only where they land changes.
    pub fn with_direction(mut self, direction: Direction) -> Self {
        self.direction = direction;
        self
    }

    /// Set the output missing data maps to. [`Value::Null`], numeric
    /// NaN, and discrete / ordinal values outside the domain produce
    /// this value instead of a range lookup — map it to a visible
    /// stand-in (a grey, a named linetype) to make missing rows show,
    /// or leave it [`Value::Null`] to drop them. Ignored by
    /// [`ScaleTypeKind::Identity`], which maps nothing.
    pub fn with_na_value(mut self, na_value: Value) -> Self {
        self.na_value = na_value;
        self
    }

    /// Set the out-of-bounds policy for continuous inputs outside the
    /// domain. See [`Self::oob`].
    pub fn with_oob(mut self, oob: OobPolicy) -> Self {
        self.oob = oob;
        self
    }

    // ── Mutators (`&mut self`; bump generation) ──

    /// Replace the continuous domain in place. Bumps the generation
    /// counter.
    ///
    /// # Panics
    ///
    /// If either endpoint has no numeric or temporal projection. See
    /// [`Self::try_set_domain_continuous`].
    pub fn set_domain_continuous<T>(&mut self, min: T, max: T)
    where
        T: Into<Value>,
    {
        if let Err(v) = self.try_set_domain_continuous(min, max) {
            panic!("set_domain_continuous: expected numeric or temporal endpoints, got {v:?}");
        }
    }

    /// [`Self::set_domain_continuous`] but hands back the offending
    /// value instead of panicking. The domain is left untouched on
    /// error.
    pub fn try_set_domain_continuous<T>(&mut self, min: T, max: T) -> Result<(), Value>
    where
        T: Into<Value>,
    {
        let (min, max) = (min.into(), max.into());
        let lo = min.as_number().ok_or(min)?;
        let hi = max.as_number().ok_or(max)?;
        self.input_range = Some(InputRange::Continuous { min: lo, max: hi });
        self.bump_generation();
        Ok(())
    }

    /// Replace the discrete domain in place. Bumps the generation
    /// counter.
    pub fn set_domain_discrete(&mut self, values: Vec<Value>) {
        self.input_range = Some(InputRange::Discrete(values));
        self.bump_generation();
    }

    /// Replace the bin edges in place. Bumps the generation counter.
    ///
    /// # Panics
    ///
    /// If the edges don't form a bin ladder: fewer than two edges, a
    /// non-finite edge, or a pair that doesn't strictly increase. Use
    /// [`Self::try_set_bins`] for edges that aren't known-good literals.
    pub fn set_bins(&mut self, edges: Vec<f64>) {
        if let Err(e) = self.try_set_bins(edges) {
            panic!("set_bins: {e}");
        }
    }

    /// [`Self::set_bins`] but hands back the reason instead of
    /// panicking. Leaves the existing edges untouched on error.
    pub fn try_set_bins(&mut self, edges: Vec<f64>) -> Result<(), BinEdgeError> {
        check_bin_edges(&edges)?;
        self.bins = Some(edges);
        self.bump_generation();
        Ok(())
    }

    /// Replace the numeric output range in place. Bumps the generation
    /// counter.
    pub fn set_range_numbers(&mut self, vs: Vec<f64>) {
        self.output_range = Some(OutputRange::Numbers(vs));
        self.bump_generation();
    }

    /// Replace the colour output range in place. Bumps the generation
    /// counter.
    pub fn set_range_colors(&mut self, vs: Vec<Color>) {
        self.output_range = Some(OutputRange::Colors(vs));
        self.bump_generation();
    }

    /// Replace the string output range in place. Bumps the generation
    /// counter.
    pub fn set_range_strings(&mut self, vs: Vec<Arc<str>>) {
        self.output_range = Some(OutputRange::Strings(vs));
        self.bump_generation();
    }

    /// Replace the linetype output range in place. Bumps the generation
    /// counter.
    pub fn set_range_linetypes(&mut self, vs: Vec<Arc<[LinetypeStep]>>) {
        self.output_range = Some(OutputRange::Linetypes(vs));
        self.bump_generation();
    }

    /// Replace the transform in place. Bumps the generation counter.
    pub fn set_transform(&mut self, t: TransformKind) {
        self.transform = Transform::of(t);
        self.bump_generation();
    }

    /// Replace the colour interpolation space in place. Bumps the
    /// generation counter.
    pub fn set_color_space(&mut self, space: ColorSpace) {
        self.color_space = space;
        self.bump_generation();
    }

    /// Replace the mapping direction in place. Bumps the generation
    /// counter.
    pub fn set_direction(&mut self, direction: Direction) {
        self.direction = direction;
        self.bump_generation();
    }

    /// Replace the out-of-bounds policy in place. Bumps the
    /// generation counter. See [`Self::with_oob`].
    pub fn set_oob(&mut self, oob: OobPolicy) {
        self.oob = oob;
        self.bump_generation();
    }

    /// Replace the missing-data output in place. Bumps the generation
    /// counter. See [`Self::with_na_value`].
    pub fn set_na_value(&mut self, na_value: Value) {
        self.na_value = na_value;
        self.bump_generation();
    }

    /// Set how major-tick density is specified. `Count` behaves as a
    /// plain tick target; `Spacing(pt)` stays symbolic until
    /// [`Self::breaks_for_extent`] resolves it against the rendered
    /// axis extent, so a resize re-derives the tick count rather than
    /// stretching a fixed one. Explicit break specs
    /// ([`Self::with_breaks`] and friends) win either way.
    pub fn with_break_target(mut self, target: BreakTarget) -> Self {
        self.break_target = target;
        self
    }

    /// Replace the break target in place. Bumps the generation
    /// counter. See [`Self::with_break_target`].
    pub fn set_break_target(&mut self, target: BreakTarget) {
        self.break_target = target;
        self.bump_generation();
    }

    /// The configured major-tick density spec. See
    /// [`Self::with_break_target`].
    pub fn break_target(&self) -> BreakTarget {
        self.break_target
    }

    // ── Break overrides (`&mut self`; bump generation) ──

    /// Pin exact break positions, overriding the scale-type's automatic
    /// algorithm. Labels still flow through the label spec / default
    /// per-variant rules; to pin labels too, use
    /// [`Self::with_breaks_labeled`].
    pub fn with_breaks(mut self, breaks: Vec<Value>) -> Self {
        self.breaks_spec = Some(BreaksSpec::Explicit(breaks));
        self
    }

    /// Replace the break override with the given pinned positions.
    /// Bumps the generation counter.
    pub fn set_breaks(&mut self, breaks: Vec<Value>) {
        self.breaks_spec = Some(BreaksSpec::Explicit(breaks));
        self.bump_generation();
    }

    /// Pin exact break positions paired with explicit label strings.
    /// Each pair contributes one tick at the given value labelled with
    /// the given string; labels take priority over the label spec for
    /// the listed values.
    pub fn with_breaks_labeled(mut self, pairs: Vec<(Value, String)>) -> Self {
        let (breaks, labels): (Vec<_>, Vec<_>) = pairs.into_iter().unzip();
        self.breaks_spec = Some(BreaksSpec::Labeled { breaks, labels });
        self
    }

    /// Replace the break override with pinned positions + labels.
    /// Bumps the generation counter.
    pub fn set_breaks_labeled(&mut self, pairs: Vec<(Value, String)>) {
        let (breaks, labels): (Vec<_>, Vec<_>) = pairs.into_iter().unzip();
        self.breaks_spec = Some(BreaksSpec::Labeled { breaks, labels });
        self.bump_generation();
    }

    /// Numeric "every N" breaks: emit multiples of `step` across the
    /// continuous domain. Applies to continuous numeric scales (and to
    /// temporal scales constructed via the plain
    /// [`continuous`]`(date_a..=date_b)` path, which treats the domain
    /// as raw f64); for calendar-aware ticks on a `temporal(...)`
    /// scale use [`Self::with_temporal_interval`].
    pub fn with_interval(mut self, step: f64) -> Self {
        self.breaks_spec = Some(BreaksSpec::NumericInterval(step));
        self
    }

    /// Replace the break override with a numeric interval. Bumps the
    /// generation counter.
    pub fn set_interval(&mut self, step: f64) {
        self.breaks_spec = Some(BreaksSpec::NumericInterval(step));
        self.bump_generation();
    }

    /// Calendar interval breaks (e.g. every 2 weeks). Applies to scales
    /// constructed via [`temporal`]; on a non-temporal scale this falls
    /// back to the default algorithm (no panic).
    pub fn with_temporal_interval(mut self, interval: TemporalInterval) -> Self {
        self.breaks_spec = Some(BreaksSpec::TemporalInterval(interval));
        self
    }

    /// Replace the break override with a calendar interval. Bumps the
    /// generation counter.
    pub fn set_temporal_interval(&mut self, interval: TemporalInterval) {
        self.breaks_spec = Some(BreaksSpec::TemporalInterval(interval));
        self.bump_generation();
    }

    /// Clear any pinned breaks / labels / interval; revert to the
    /// scale type's automatic algorithm. Bumps the generation counter.
    pub fn clear_breaks(&mut self) {
        self.breaks_spec = None;
        self.bump_generation();
    }

    // ── Minor-break overrides (`&mut self`; bump generation) ──

    /// Pin exact minor (sub-tick) positions, overriding the scale-type's
    /// automatic minor algorithm. An empty vector draws no minors at all.
    pub fn with_minor_breaks(mut self, breaks: Vec<Value>) -> Self {
        self.minor_breaks_spec = Some(MinorBreaksSpec::Explicit(breaks));
        self
    }

    /// Replace the minor-break override with the given pinned positions.
    /// Bumps the generation counter.
    pub fn set_minor_breaks(&mut self, breaks: Vec<Value>) {
        self.minor_breaks_spec = Some(MinorBreaksSpec::Explicit(breaks));
        self.bump_generation();
    }

    /// Place `per_interval` evenly-spaced minors between each
    /// consecutive pair of major breaks. `0` draws no minors.
    pub fn with_minor_count(mut self, per_interval: usize) -> Self {
        self.minor_breaks_spec = Some(MinorBreaksSpec::CountBetween(per_interval));
        self
    }

    /// Replace the minor-break override with a per-interval count.
    /// Bumps the generation counter.
    pub fn set_minor_count(&mut self, per_interval: usize) {
        self.minor_breaks_spec = Some(MinorBreaksSpec::CountBetween(per_interval));
        self.bump_generation();
    }

    /// Numeric "every N" minors: multiples of `step` across the
    /// continuous domain, skipping positions that already carry a major
    /// break. For calendar-aware minors on a [`temporal`] scale use
    /// [`Self::with_minor_temporal_interval`].
    pub fn with_minor_interval(mut self, step: f64) -> Self {
        self.minor_breaks_spec = Some(MinorBreaksSpec::NumericInterval(step));
        self
    }

    /// Replace the minor-break override with a numeric interval. Bumps
    /// the generation counter.
    pub fn set_minor_interval(&mut self, step: f64) {
        self.minor_breaks_spec = Some(MinorBreaksSpec::NumericInterval(step));
        self.bump_generation();
    }

    /// Calendar interval minors (e.g. every week), skipping positions
    /// that already carry a major break. Applies to scales constructed
    /// via [`temporal`]; on a non-temporal scale this falls back to the
    /// automatic algorithm (no panic).
    pub fn with_minor_temporal_interval(mut self, interval: TemporalInterval) -> Self {
        self.minor_breaks_spec = Some(MinorBreaksSpec::TemporalInterval(interval));
        self
    }

    /// Replace the minor-break override with a calendar interval. Bumps
    /// the generation counter.
    pub fn set_minor_temporal_interval(&mut self, interval: TemporalInterval) {
        self.minor_breaks_spec = Some(MinorBreaksSpec::TemporalInterval(interval));
        self.bump_generation();
    }

    /// Clear any pinned minor breaks / count / interval; revert to the
    /// scale type's automatic algorithm. Bumps the generation counter.
    pub fn clear_minor_breaks(&mut self) {
        self.minor_breaks_spec = None;
        self.bump_generation();
    }

    // ── Label spec ──

    /// Set the break-label spec: a [`Value`]-keyed rename / suppress
    /// table plus a fallback [`Template`], re-rendered against whatever
    /// break set the scale currently produces (viewport resize,
    /// re-domain). Overrides the default per-variant labels for every
    /// break the table doesn't name. Explicit labels set via
    /// [`Self::with_breaks_labeled`] still take priority for the
    /// values they cover.
    pub fn with_labels(mut self, labels: LabelSpec) -> Self {
        self.labels = labels;
        self
    }

    /// Replace the label spec in place. Bumps the generation counter.
    /// See [`Self::with_labels`].
    pub fn set_labels(&mut self, labels: LabelSpec) {
        self.labels = labels;
        self.bump_generation();
    }

    /// Borrow the break-label spec. See [`Self::with_labels`].
    pub fn labels(&self) -> &LabelSpec {
        &self.labels
    }

    fn bump_generation(&mut self) {
        self.generation += 1;
    }

    // ── Operations ──

    /// Map an input value to its scaled output. Dispatches on
    /// [`Self::scale_type_kind`] into the matching free function from
    /// [`crate::scales`].
    pub fn map(&self, input: &Value) -> Value {
        match self.scale_type {
            ScaleTypeKind::Continuous | ScaleTypeKind::Temporal(_) => {
                let owned;
                let input = if self.oob == OobPolicy::Keep {
                    input
                } else {
                    // Censor / squish against the domain: censored
                    // observations take the NA value, squished clamp
                    // to the edge and map normally.
                    match (input.as_number(), self.input_range.as_ref()) {
                        (Some(v), Some(InputRange::Continuous { min, max })) => {
                            match self.oob.apply(v, *min, *max) {
                                Some(v) => {
                                    owned = Value::Number(v);
                                    &owned
                                }
                                None => return self.na_value.clone(),
                            }
                        }
                        _ => input,
                    }
                };
                continuous_map(
                    input,
                    self.input_range.as_ref(),
                    self.output_range.as_ref(),
                    &self.na_value,
                    &self.transform,
                    self.color_space,
                    self.direction,
                )
            }
            ScaleTypeKind::Discrete => {
                let domain = match self.input_range.as_ref() {
                    Some(InputRange::Discrete(d)) => d,
                    _ => return Value::Null,
                };
                let idx = self.discrete_domain_index(domain, input);
                discrete_map_at(
                    idx,
                    domain.len(),
                    self.output_range.as_ref(),
                    &self.na_value,
                    self.direction,
                )
            }
            ScaleTypeKind::Ordinal => {
                let domain = match self.input_range.as_ref() {
                    Some(InputRange::Discrete(d)) => d,
                    _ => return Value::Null,
                };
                let idx = self.discrete_domain_index(domain, input);
                ordinal_map_at(
                    idx,
                    domain.len(),
                    self.output_range.as_ref(),
                    &self.na_value,
                    self.color_space,
                    self.direction,
                )
            }
            // Bins are `[e_i, e_{i+1})` with a closed top edge on the
            // last bin — `Closed::Left`; there is no scale-level knob
            // for the right-closed convention.
            ScaleTypeKind::Binned => binned_map(
                input,
                self.input_range.as_ref(),
                self.bins.as_deref(),
                self.output_range.as_ref(),
                &self.na_value,
                self.color_space,
                self.direction,
                Closed::Left,
            ),
            ScaleTypeKind::Identity => identity_map(input),
        }
    }

    /// The input's position in a discrete domain, via the cached
    /// hash→index map (built on first use, rebuilt once per generation).
    /// Identical result to `domain.iter().position(...)`: a hash hit is
    /// confirmed with `key_eq`, and anything else — an unknown value or
    /// a vanishingly unlikely hash collision — falls back to the scan.
    fn discrete_domain_index(&self, domain: &[Value], input: &Value) -> Option<usize> {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::Hasher;

        /// Domain size at which the cached hash map starts paying for
        /// its lock + hashing: below it the leftmost-match scan is
        /// already faster, and both are O(small).
        const SCAN_THRESHOLD: usize = 16;
        if domain.len() <= SCAN_THRESHOLD {
            return domain.iter().position(|d| d.key_eq(input));
        }

        let hash_of = |v: &Value| {
            let mut h = DefaultHasher::new();
            v.key_hash(&mut h);
            h.finish()
        };
        let mut cache = self.discrete_index.lock().unwrap();
        let stale = match &*cache {
            Some((gen, _)) => *gen != self.generation,
            None => true,
        };
        if stale {
            let mut map = std::collections::HashMap::with_capacity(domain.len());
            for (idx, d) in domain.iter().enumerate() {
                // First entry wins on duplicate domain values, matching
                // the scan's leftmost-match result.
                map.entry(hash_of(d)).or_insert(idx);
            }
            *cache = Some((self.generation, map));
        }
        let Some((_, map)) = &*cache else {
            unreachable!("cache populated above")
        };
        match map.get(&hash_of(input)) {
            Some(&idx) if domain[idx].key_eq(input) => Some(idx),
            _ => domain.iter().position(|d| d.key_eq(input)),
        }
    }

    /// Position a break value on the panel, for axis ticks, gridlines and
    /// other chrome that anchors a label to the value it names.
    ///
    /// Differs from [`Self::map`] only for [`ScaleTypeKind::Binned`],
    /// whose data mapping sends every value to the centre of its bin. A
    /// binned scale's breaks are its bin edges, so mapping them as data
    /// would draw each edge inside a bin — and collapse two edges of the
    /// same bin onto one position. This returns the value's own domain
    /// fraction instead. Every other family positions breaks exactly
    /// where it positions data, and delegates.
    pub fn map_break(&self, input: &Value) -> Value {
        match self.scale_type {
            ScaleTypeKind::Binned => {
                binned_map_break(input, self.input_range.as_ref(), self.direction)
            }
            _ => self.map(input),
        }
    }

    /// Like [`Self::map`] but additionally applies a band-fraction offset
    /// in the scale's band space. The offset is multiplied by the band
    /// width of the bin containing `input` (see
    /// [`Self::band_width_at`]) before being added to the nominal mapped
    /// fraction.
    ///
    /// - `band_offset` units: fraction of the input's own band width.
    ///   `0.0` is the band centre; `±0.5` reaches the band's left/right
    ///   edge. The offset isn't clamped — values outside `[-0.5, 0.5]`
    ///   extend past the band into neighbouring slots.
    /// - Continuous scales return `0.0` from `band_width_at`, so the
    ///   offset is a no-op there.
    /// - Non-numeric `map()` outputs (e.g. Color) ignore the offset and
    ///   pass through unchanged.
    /// - Under [`Direction::Reversed`] the offset points the other way,
    ///   so it stays anchored to the domain rather than to the panel: a
    ///   reversed axis mirrors within-band placement along with
    ///   everything else drawn on it.
    pub fn map_with_offset(&self, input: &Value, band_offset: f64) -> Value {
        let base = self.map(input);
        if band_offset == 0.0 {
            return base;
        }
        let band_offset = if self.direction.is_reversed() {
            -band_offset
        } else {
            band_offset
        };
        match base {
            Value::Number(f) => {
                let bw = self.band_width_at(input);
                Value::Number(f + band_offset * bw)
            }
            other => other,
        }
    }

    /// Tick / category positions in **input** space. `n` is a target for
    /// continuous scales; discrete / ordinal ignore it and return every
    /// domain entry.
    ///
    /// When a [`BreaksSpec`] has been set via [`Self::with_breaks`] /
    /// [`Self::with_interval`] / etc., the override takes precedence
    /// and `n` is ignored. A mismatch between override variant and
    /// scale type (e.g. [`BreaksSpec::TemporalInterval`] on a numeric
    /// scale) silently falls back to the automatic algorithm.
    pub fn breaks(&self, n: usize) -> Vec<Value> {
        if let Ok(cache) = self.breaks_cache.lock() {
            if let Some((gen, cached_n, values, _)) = cache.as_ref() {
                if *gen == self.generation && *cached_n == n {
                    return values.clone();
                }
            }
        }
        let computed = self
            .breaks_spec
            .as_ref()
            .and_then(|spec| self.breaks_from_spec(spec))
            .unwrap_or_else(|| self.breaks_auto(n));
        if let Ok(mut cache) = self.breaks_cache.lock() {
            // Labels resolve here, against the whole break set, so a
            // plain-`{}` template renders every numeric break at the
            // set's shared decimal precision.
            let labels = self.labels.labels(&computed);
            *cache = Some((self.generation, n, computed.clone(), labels));
        }
        computed
    }

    /// Breaks at the scale's configured [`BreakTarget`], resolved
    /// against the rendered axis extent in pt. `Count` ignores the
    /// extent; `Spacing` divides it out — approximately, since the
    /// break algorithm still picks the positions. Explicit break
    /// specs win either way, as in [`Self::breaks`].
    ///
    /// Callers that don't know an extent — a measure pass before
    /// layout, a discrete legend — should call [`Self::breaks`] with
    /// an explicit count instead; resolving `Spacing` without a real
    /// extent degrades to [`DEFAULT_BREAK_COUNT`].
    pub fn breaks_for_extent(&self, axis_len_pt: f64) -> Vec<Value> {
        self.breaks(resolve_target(self.break_target, axis_len_pt))
    }

    /// Minor breaks matching [`Self::breaks_for_extent`]'s majors: the
    /// target resolves against the same extent before subdivision.
    pub fn minor_breaks_for_extent(&self, axis_len_pt: f64) -> Vec<Value> {
        self.minor_breaks(resolve_target(self.break_target, axis_len_pt))
    }

    // Scale-type's automatic break algorithm — extracted so `breaks`
    // can short-circuit on a `breaks_spec` override and fall back here
    // for mismatches.
    fn breaks_auto(&self, n: usize) -> Vec<Value> {
        match self.scale_type {
            ScaleTypeKind::Continuous => {
                continuous_breaks(self.input_range.as_ref(), &self.transform, n)
            }
            ScaleTypeKind::Temporal(unit) => temporal_breaks(self.input_range.as_ref(), unit, n),
            ScaleTypeKind::Discrete | ScaleTypeKind::Ordinal => {
                discrete_breaks(self.input_range.as_ref())
            }
            ScaleTypeKind::Binned => binned_breaks(self.bins.as_deref()),
            ScaleTypeKind::Identity => Vec::new(),
        }
    }

    // Apply a user-supplied `BreaksSpec`. Returns `None` when the spec
    // is incompatible with the scale type (caller falls back to
    // `breaks_auto`).
    fn breaks_from_spec(&self, spec: &BreaksSpec) -> Option<Vec<Value>> {
        match spec {
            BreaksSpec::Explicit(vs) => Some(vs.clone()),
            BreaksSpec::Labeled { breaks, .. } => Some(breaks.clone()),
            BreaksSpec::NumericInterval(step) => self.breaks_numeric_interval(*step),
            BreaksSpec::TemporalInterval(interval) => match self.scale_type {
                ScaleTypeKind::Temporal(unit) => Some(temporal_breaks_with_interval(
                    self.input_range.as_ref(),
                    unit,
                    *interval,
                )),
                _ => None,
            },
        }
    }

    // Numeric "every N" — multiples of `step` intersected with the
    // continuous domain. Returns `None` on non-continuous scales or
    // invalid steps so the caller falls back.
    fn breaks_numeric_interval(&self, step: f64) -> Option<Vec<Value>> {
        Some(
            self.numeric_interval_positions(step)?
                .into_iter()
                .map(Value::Number)
                .collect(),
        )
    }

    // Raw f64 positions for a numeric "every N" spec, shared by the
    // major and minor paths.
    fn numeric_interval_positions(&self, step: f64) -> Option<Vec<f64>> {
        if !step.is_finite() || step <= 0.0 {
            return None;
        }
        let (min, max) = match self.input_range.as_ref()? {
            InputRange::Continuous { min, max } => (*min, *max),
            _ => return None,
        };
        if !min.is_finite() || !max.is_finite() || min > max {
            return None;
        }
        let first_k = (min / step).ceil();
        let last_k = (max / step).floor();
        if last_k < first_k {
            return Some(Vec::new());
        }
        let count = ((last_k - first_k) as usize).saturating_add(1);
        let mut out = Vec::with_capacity(count);
        let mut k = first_k;
        while k <= last_k {
            out.push(k * step);
            k += 1.0;
        }
        Some(out)
    }

    /// Minor (sub-tick) positions in input space. Empty for non-continuous
    /// scale types. For continuous scales the algorithm is transform-
    /// aware: log scales emit geometric 2..9 between decades; sqrt /
    /// identity / etc. emit one midpoint between consecutive majors.
    /// For temporal scales it emits sub-unit calendar ticks (year →
    /// quarter, month → week, …) — subdividing the interval pinned by
    /// [`Self::with_temporal_interval`] when there is one, and the
    /// interval the tick target `n` implies otherwise.
    ///
    /// When a [`MinorBreaksSpec`] has been set via
    /// [`Self::with_minor_breaks`] / [`Self::with_minor_count`] / etc.,
    /// the override takes precedence. A mismatch between override
    /// variant and scale type (e.g.
    /// [`MinorBreaksSpec::TemporalInterval`] on a numeric scale)
    /// silently falls back to the automatic algorithm.
    pub fn minor_breaks(&self, n: usize) -> Vec<Value> {
        if let Some(spec) = &self.minor_breaks_spec {
            if let Some(ms) = self.minor_breaks_from_spec(spec, n) {
                return ms;
            }
        }
        self.minor_breaks_auto(n)
    }

    // Scale-type's automatic minor-break algorithm — extracted so
    // `minor_breaks` can short-circuit on a `minor_breaks_spec` override
    // and fall back here for mismatches.
    fn minor_breaks_auto(&self, n: usize) -> Vec<Value> {
        match self.scale_type {
            ScaleTypeKind::Continuous => {
                let majors = self.breaks(n);
                continuous_minor_breaks(self.input_range.as_ref(), &self.transform, &majors)
            }
            ScaleTypeKind::Temporal(unit) => {
                // A calendar interval pinned on the majors drives the
                // minors too: subdivide the interval the caller asked
                // for, not the one the target tick count would pick.
                if let Some(BreaksSpec::TemporalInterval(interval)) = &self.breaks_spec {
                    return temporal_minor_breaks_with_interval(
                        self.input_range.as_ref(),
                        unit,
                        *interval,
                    );
                }
                let majors = self.breaks(n);
                temporal_minor_breaks(self.input_range.as_ref(), unit, &majors, n)
            }
            _ => Vec::new(),
        }
    }

    // Apply a user-supplied `MinorBreaksSpec`. Returns `None` when the
    // spec is incompatible with the scale type (caller falls back to
    // `minor_breaks_auto`).
    fn minor_breaks_from_spec(&self, spec: &MinorBreaksSpec, n: usize) -> Option<Vec<Value>> {
        match spec {
            MinorBreaksSpec::Explicit(vs) => Some(vs.clone()),
            MinorBreaksSpec::CountBetween(per_interval) => {
                self.minor_breaks_count_between(*per_interval, n)
            }
            MinorBreaksSpec::NumericInterval(step) => {
                let raw = self.numeric_interval_positions(*step)?;
                let raw = self.drop_major_positions(raw, n, step.abs() * 1e-9);
                Some(self.wrap_positions(raw))
            }
            MinorBreaksSpec::TemporalInterval(interval) => match self.scale_type {
                ScaleTypeKind::Temporal(unit) => {
                    let raw: Vec<f64> =
                        temporal_breaks_with_interval(self.input_range.as_ref(), unit, *interval)
                            .iter()
                            .filter_map(|v| v.as_number())
                            .collect();
                    let raw = self.drop_major_positions(raw, n, 0.0);
                    Some(self.wrap_positions(raw))
                }
                _ => None,
            },
        }
    }

    // Evenly subdivide the gaps between consecutive major breaks.
    // Non-numeric majors (a discrete domain) leave nothing to subdivide.
    fn minor_breaks_count_between(&self, per_interval: usize, n: usize) -> Option<Vec<Value>> {
        if per_interval == 0 {
            return Some(Vec::new());
        }
        let majors: Vec<f64> = self
            .breaks(n)
            .iter()
            .filter_map(|v| v.as_number())
            .collect();
        if majors.len() < 2 {
            return Some(Vec::new());
        }
        let raw = linear_minor_breaks_between(&majors, per_interval);
        Some(self.wrap_positions(raw))
    }

    // Drop positions that already carry a major break: minor ticks sit
    // *between* majors by convention (log minors skip the decade powers,
    // calendar minors skip the aligned major), so an interval that
    // divides the major spacing evenly must not double-draw.
    fn drop_major_positions(&self, positions: Vec<f64>, n: usize, tol: f64) -> Vec<f64> {
        let majors: Vec<f64> = self
            .breaks(n)
            .iter()
            .filter_map(|v| v.as_number())
            .collect();
        positions
            .into_iter()
            .filter(|p| !majors.iter().any(|m| (m - p).abs() <= tol))
            .collect()
    }

    // Type raw f64 positions as break values: temporal scales get their
    // calendar variant back, every other family stays numeric.
    fn wrap_positions(&self, positions: Vec<f64>) -> Vec<Value> {
        match self.scale_type {
            ScaleTypeKind::Temporal(unit) => positions
                .into_iter()
                .map(|raw| wrap_temporal_value(raw, unit))
                .collect(),
            _ => positions.into_iter().map(Value::Number).collect(),
        }
    }

    /// Format a value as its tick label.
    ///
    /// Precedence (highest first): an explicit [`BreaksSpec::Labeled`]
    /// label for `v`, a rename entry in the [`LabelSpec`]
    /// ([`Self::with_labels`]), then the spec's fallback template — the
    /// default per-variant rendering when no template is set. When `v`
    /// is one of the scale's current memoized breaks its label is the
    /// one resolved against that whole break set, so numbers share a
    /// decimal precision; anything else renders value-locally. A
    /// suppressed break — and [`Value::Null`] — renders as an empty
    /// string.
    pub fn format(&self, v: &Value) -> String {
        if let Some(BreaksSpec::Labeled { breaks, labels }) = &self.breaks_spec {
            if let Some(i) = breaks.iter().position(|b| b.key_eq(v)) {
                return labels[i].clone();
            }
        }
        if let Some(label) = self.cached_label(v) {
            return label;
        }
        self.labels.label(v).unwrap_or_default()
    }

    // The label `v` carries in the memoized break set, if `v` is one of
    // those breaks. `None` — no cache, a stale one, or `v` not among
    // the breaks — sends the caller to value-local rendering.
    fn cached_label(&self, v: &Value) -> Option<String> {
        let cache = self.breaks_cache.lock().ok()?;
        let (gen, _, breaks, labels) = cache.as_ref()?;
        if *gen != self.generation {
            return None;
        }
        let i = breaks.iter().position(|b| b.key_eq(v))?;
        Some(labels[i].clone().unwrap_or_default())
    }

    /// Band width as a fraction of the panel (in `[0, 1]`). Continuous
    /// scales return `0.0`; discrete-family scales return `1.0 / n_bands`.
    pub fn band_width(&self) -> f64 {
        match self.scale_type {
            ScaleTypeKind::Continuous | ScaleTypeKind::Temporal(_) => 0.0,
            ScaleTypeKind::Discrete | ScaleTypeKind::Ordinal => {
                discrete_band_width(self.input_range.as_ref())
            }
            ScaleTypeKind::Binned => binned_band_width(self.bins.as_deref()),
            ScaleTypeKind::Identity => 0.0,
        }
    }

    /// Width (as panel fraction) of the band containing `input`. For
    /// uniform-band scales this matches [`Self::band_width`]; for
    /// [`ScaleTypeKind::Binned`] with non-uniform widths it returns the
    /// specific bin's width. Used by [`Self::map_with_offset`].
    pub fn band_width_at(&self, input: &Value) -> f64 {
        match self.scale_type {
            ScaleTypeKind::Binned => binned_band_width_at(
                input,
                self.input_range.as_ref(),
                self.bins.as_deref(),
                Closed::Left,
            ),
            _ => self.band_width(),
        }
    }

    // ── Accessors ──

    /// Discriminator for this scale's family.
    pub fn scale_type_kind(&self) -> ScaleTypeKind {
        self.scale_type
    }

    /// Borrow the [`Transform`].
    pub fn transform(&self) -> &Transform {
        &self.transform
    }

    /// Borrow the configured input domain, if any.
    pub fn input_range(&self) -> Option<&InputRange> {
        self.input_range.as_ref()
    }

    /// Borrow the configured output range, if any.
    pub fn output_range(&self) -> Option<&OutputRange> {
        self.output_range.as_ref()
    }

    /// Which way this scale's mapping runs across its domain.
    pub fn direction(&self) -> Direction {
        self.direction
    }

    /// The out-of-bounds policy: what a continuous input outside the
    /// domain maps to. Position mapping honours it too — a censored
    /// fraction is NaN, so the row drops out of the geom rather than
    /// clipping at the panel or, on a full-circle polar plot,
    /// wrapping round the disk.
    pub fn oob(&self) -> OobPolicy {
        self.oob
    }

    /// The space this scale's colour output range interpolates through.
    /// The output missing data maps to. See [`Self::with_na_value`].
    pub fn na_value(&self) -> &Value {
        &self.na_value
    }

    pub fn color_space(&self) -> ColorSpace {
        self.color_space
    }

    /// Borrow the configured bin edges. Only [`ScaleTypeKind::Binned`]
    /// consults them.
    pub fn bins(&self) -> Option<&[f64]> {
        self.bins.as_deref()
    }

    /// Borrow the configured break override, if any. `None` ⇒ the scale
    /// uses its automatic break algorithm.
    pub fn breaks_spec(&self) -> Option<&BreaksSpec> {
        self.breaks_spec.as_ref()
    }

    /// Borrow the configured minor-break override, if any. `None` ⇒ the
    /// scale uses its automatic minor-break algorithm.
    pub fn minor_breaks_spec(&self) -> Option<&MinorBreaksSpec> {
        self.minor_breaks_spec.as_ref()
    }

    /// Monotonic counter incremented on every mutation. Keys
    /// [`Self::breaks`]'s memo, and is the invalidation signal any
    /// further per-channel cache should use rather than comparing
    /// values.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// True when `other` lays out the same legend domain as this scale:
    /// same family, transform, input domain and bin edges, and the same
    /// break values carrying the same labels under `locale`.
    ///
    /// This is deliberately blind to the **output** range — a colour
    /// scale and a shape scale over one shared domain are equivalent,
    /// which is exactly the case where their legends should collapse
    /// into a single set of rows drawn with both key glyphs. Two
    /// separately configured scales that end up describing the same
    /// values compare equal, so collapse doesn't depend on the two
    /// legends naming the same registry entry. [`Direction`] counts as
    /// part of the output mapping for the same reason: a legend lists
    /// its domain in domain order whichever way the scale runs, so a
    /// reversed scale lays out the same rows.
    pub fn legend_equivalent_to(&self, other: &Scale) -> bool {
        if self.scale_type != other.scale_type
            || self.transform != other.transform
            || self.input_range != other.input_range
            || self.bins != other.bins
        {
            return false;
        }
        let mine = self.breaks(DEFAULT_BREAK_COUNT);
        let theirs = other.breaks(DEFAULT_BREAK_COUNT);
        mine.len() == theirs.len()
            && mine
                .iter()
                .zip(theirs.iter())
                .all(|(a, b)| a.key_eq(b) && self.format(a) == other.format(b))
    }

    /// True when `other` both lays out the same legend domain (see
    /// [`Self::legend_equivalent_to`]) **and** carries the same output
    /// range, so the two scales map every input to the same visual.
    ///
    /// This is the check for legends that display the range itself
    /// rather than one glyph per break — a colorbar over a viridis ramp
    /// and one over a magma ramp share a domain but draw different bars.
    /// Two scales carrying the same colour stops but interpolating them
    /// in different spaces draw different bars too, so the interpolation
    /// space counts as part of the visual — as does the direction the
    /// ramp runs in.
    pub fn visual_equivalent_to(&self, other: &Scale) -> bool {
        self.output_range == other.output_range
            && self.color_space == other.color_space
            && self.direction == other.direction
            && self.legend_equivalent_to(other)
    }
}

impl std::fmt::Debug for Scale {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Scale")
            .field("scale_type", &self.scale_type)
            .field("transform", &self.transform)
            .field("input_range", &self.input_range)
            .field("output_range", &self.output_range)
            .field("bins", &self.bins)
            .field("breaks_spec", &self.breaks_spec)
            .field("minor_breaks_spec", &self.minor_breaks_spec)
            .field("color_space", &self.color_space)
            .field("direction", &self.direction)
            .field("break_target", &self.break_target)
            .field("labels", &self.labels)
            .field("generation", &self.generation)
            .finish()
    }
}

// ─── ScaleRegistry ───────────────────────────────────────────────────────────

/// Named registry of scales — the single source of truth for scale state
/// in a [`PlotComposition`](crate::plot) orchestrator. Plots reference
/// scales by name through their channel bindings; the registry owns the
/// `Scale` instances.
///
/// A thin `HashMap` wrapper. The orchestrator owns the registry and
/// exposes mutators that flip dirty flags; callers building one by hand
/// (e.g. for tests or orchestrator-free renders) can use the
/// [`Self::insert`] / [`Self::remove`] surface directly.
#[derive(Default, Clone, Debug)]
pub struct ScaleRegistry {
    scales: HashMap<String, Scale>,
}

impl ScaleRegistry {
    /// Empty registry — no scales registered.
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert a scale under `name`, replacing any previous entry.
    pub fn insert(&mut self, name: impl Into<String>, scale: Scale) {
        self.scales.insert(name.into(), scale);
    }

    /// Chainable variant of [`Self::insert`].
    pub fn with(mut self, name: impl Into<String>, scale: Scale) -> Self {
        self.insert(name, scale);
        self
    }

    /// Remove a scale by name. Returns the removed scale if present.
    pub fn remove(&mut self, name: &str) -> Option<Scale> {
        self.scales.remove(name)
    }

    /// Read a scale by name.
    pub fn get(&self, name: &str) -> Option<&Scale> {
        self.scales.get(name)
    }

    /// Mutable read by name — used by the orchestrator's `update_scale`.
    pub(crate) fn get_mut(&mut self, name: &str) -> Option<&mut Scale> {
        self.scales.get_mut(name)
    }

    /// Iterate `(name, scale)` pairs. Order is unspecified.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Scale)> + '_ {
        self.scales.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// Iterate just the registered names. Order is unspecified.
    pub fn names(&self) -> impl Iterator<Item = &str> + '_ {
        self.scales.keys().map(|s| s.as_str())
    }

    /// True if a scale with `name` is registered.
    pub fn contains(&self, name: &str) -> bool {
        self.scales.contains_key(name)
    }

    /// Number of registered scales.
    pub fn len(&self) -> usize {
        self.scales.len()
    }

    /// True when no scales are registered.
    pub fn is_empty(&self) -> bool {
        self.scales.is_empty()
    }
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    /// A domain past the scan threshold maps through the cached
    /// hash→index path; assert it agrees with the scan's answers.
    #[test]
    fn discrete_map_with_a_large_domain_matches_the_scan() {
        let domain: Vec<Value> = (0..200).map(|i| Value::from(format!("cat-{i}"))).collect();
        let s = Scale::new(ScaleTypeKind::Discrete).domain_discrete(domain.clone());
        let n = domain.len() as f64;
        for (idx, v) in domain.iter().enumerate() {
            let expected = Value::Number((idx as f64 + 0.5) / n);
            assert!(s.map(v).key_eq(&expected), "domain entry {idx}");
        }
        // Unknown values map to Null, and keep doing so on repeat
        // lookups (a miss must not poison the cache).
        assert!(s.map(&Value::from("nope")).is_null());
        assert!(s.map(&Value::from("nope")).is_null());
    }

    /// Mutating the domain bumps the generation, so the cached index
    /// rebuilds instead of answering from the old domain.
    #[test]
    fn discrete_index_cache_rebuilds_after_a_domain_replace() {
        let mut s = Scale::new(ScaleTypeKind::Discrete)
            .domain_discrete((0..200).map(|i| Value::from(format!("cat-{i}"))));
        assert!(s
            .map(&Value::from("cat-7"))
            .key_eq(&Value::Number(7.5 / 200.0)));
        // Same size, shifted membership: a stale cache would answer
        // from the old positions.
        s.set_domain_discrete((0..200).map(|i| Value::from(format!("new-{i}"))).collect());
        assert!(s.map(&Value::from("cat-7")).is_null());
        assert!(s
            .map(&Value::from("new-7"))
            .key_eq(&Value::Number(7.5 / 200.0)));
    }

    #[test]
    fn default_labels_render_per_variant() {
        let n = continuous(0.0..=1.0);
        let d = Scale::new(ScaleTypeKind::Temporal(TemporalUnit::Date));
        let date = Value::Date(crate::scales::value::Date::from_ymd(2024, 3, 7).to_days());
        assert_eq!(n.format(&Value::Number(0.5)), "0.5");
        assert_eq!(d.format(&date), "2024-03-07");
    }

    #[test]
    fn a_label_spec_renames_suppresses_and_templates() {
        let mut spec = LabelSpec::new();
        spec.rename(Value::Number(0.0), "nil")
            .suppress(Value::Number(1.0))
            .set_template("{:num %.2f}");
        let s = continuous(0.0..=1.0).with_labels(spec);
        assert_eq!(s.format(&Value::Number(0.0)), "nil");
        assert_eq!(s.format(&Value::Number(1.0)), "");
        assert_eq!(s.format(&Value::Number(0.5)), "0.50");
    }

    #[test]
    fn explicit_labeled_breaks_outrank_the_label_spec() {
        let mut spec = LabelSpec::new();
        spec.rename(Value::Number(0.0), "spec");
        let s = continuous(0.0..=2.0)
            .with_breaks_labeled(vec![(Value::Number(0.0), "explicit".to_string())])
            .with_labels(spec);
        assert_eq!(s.format(&Value::Number(0.0)), "explicit");
    }

    #[test]
    fn current_breaks_share_a_decimal_precision() {
        let s = continuous(54.25..=55.75).with_breaks(vec![
            Value::Number(54.5),
            Value::Number(55.0),
            Value::Number(55.5),
        ]);
        // The break memo is what shares the set, so breaks must be
        // asked for first — exactly the order chrome does it in.
        let _ = s.breaks(DEFAULT_BREAK_COUNT);
        assert_eq!(s.format(&Value::Number(55.0)), "55.0");
        // A value outside the break set renders value-locally.
        assert_eq!(s.format(&Value::Number(55.0 + 100.0)), "155");
    }

    #[test]
    fn labels_survive_clone() {
        let mut spec = LabelSpec::new();
        spec.set_template("{:num %.1f}");
        let s = identity().with_labels(spec);
        assert_eq!(s.clone().format(&Value::Number(3.0)), "3.0");
    }

    #[test]
    fn set_labels_replaces_the_spec() {
        let mut s = identity();
        let mut spec = LabelSpec::new();
        spec.set_template("{:num %.1f}");
        s.set_labels(spec);
        assert_eq!(s.format(&Value::Number(1.0)), "1.0");
        s.set_labels(LabelSpec::new());
        assert_eq!(s.format(&Value::Number(1.0)), "1");
    }

    // ── Break targets ──

    // `Value` has no `PartialEq`; break sets compare by `key_eq`.
    fn same_breaks(a: &[Value], b: &[Value]) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.key_eq(y))
    }

    #[test]
    fn the_default_target_is_the_default_count() {
        assert_eq!(
            identity().break_target(),
            BreakTarget::Count(DEFAULT_BREAK_COUNT)
        );
    }

    #[test]
    fn a_count_target_ignores_the_extent() {
        let s = continuous(0.0..=100.0).with_break_target(BreakTarget::Count(4));
        let a = s.breaks_for_extent(100.0);
        let b = s.breaks_for_extent(10_000.0);
        assert!(same_breaks(&a, &b));
    }

    #[test]
    fn a_spacing_target_resolves_against_the_extent() {
        let s = continuous(0.0..=100.0).with_break_target(BreakTarget::Spacing(10.0));
        let tight = s.breaks_for_extent(50.0);
        let wide = s.breaks_for_extent(500.0);
        assert!(
            wide.len() > tight.len(),
            "a longer axis should take more ticks: {} vs {}",
            tight.len(),
            wide.len()
        );
    }

    #[test]
    fn a_spacing_target_without_a_usable_extent_degrades_to_the_default_count() {
        let s = continuous(0.0..=100.0).with_break_target(BreakTarget::Spacing(10.0));
        // Only a non-finite extent is unusable — zero resolves to the
        // two-tick floor instead.
        let degenerate = s.breaks_for_extent(f64::NAN);
        let default = s.breaks(DEFAULT_BREAK_COUNT);
        assert!(same_breaks(&degenerate, &default));
    }

    #[test]
    fn explicit_breaks_win_over_a_spacing_target() {
        let s = continuous(0.0..=100.0)
            .with_break_target(BreakTarget::Spacing(1.0))
            .with_breaks(vec![Value::Number(0.0), Value::Number(50.0)]);
        assert_eq!(s.breaks_for_extent(500.0).len(), 2);
    }

    #[test]
    fn breaks_memo_follows_the_generation_counter() {
        // The memo is keyed on `(generation, n)`, so a domain change has
        // to invalidate it and a different tick target must not collide
        // with a cached one.
        let nums =
            |vs: Vec<Value>| -> Vec<f64> { vs.iter().filter_map(|v| v.as_number()).collect() };
        let mut s = continuous(0.0..=10.0);
        let first = nums(s.breaks(5));
        assert_eq!(
            first,
            nums(s.breaks(5)),
            "a repeat call must agree with itself"
        );

        let coarser = nums(s.breaks(3));
        assert_eq!(
            coarser,
            nums(s.breaks(3)),
            "the tick target is part of the key"
        );

        s.set_domain_continuous(0.0, 1000.0);
        let after = nums(s.breaks(5));
        assert_ne!(
            first, after,
            "a domain change must not serve the stale break set"
        );
        assert_eq!(after, nums(s.breaks(5)));
    }

    #[test]
    fn scale_and_registry_are_send_and_sync() {
        // A `Scale` is a plain value bundle plus an `Arc<LabelFormatter>`
        // whose bound requires `Send + Sync`, so scales can be built on a
        // worker thread and shared across threads. `Plot` is not — geoms
        // memoize shaped text behind `RefCell` — which is why the
        // registry is the sharing boundary.
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Scale>();
        assert_send_sync::<ScaleRegistry>();
    }
    use crate::scales::value::{Date, DateTime, Time};

    fn approx(a: f64, b: f64, tol: f64, msg: &str) {
        assert!((a - b).abs() < tol, "{msg}: {a} ≠ {b}");
    }

    // ── Continuous ──

    #[test]
    fn continuous_map_normalised() {
        let s = continuous(0.0..=10.0);
        approx(
            s.map(&Value::Number(0.0)).as_number().unwrap(),
            0.0,
            1e-12,
            "lo",
        );
        approx(
            s.map(&Value::Number(5.0)).as_number().unwrap(),
            0.5,
            1e-12,
            "mid",
        );
        approx(
            s.map(&Value::Number(10.0)).as_number().unwrap(),
            1.0,
            1e-12,
            "hi",
        );
    }

    #[test]
    fn continuous_extrapolates_outside_domain() {
        let s = continuous(0.0..=10.0);
        approx(
            s.map(&Value::Number(-5.0)).as_number().unwrap(),
            -0.5,
            1e-12,
            "below",
        );
        approx(
            s.map(&Value::Number(15.0)).as_number().unwrap(),
            1.5,
            1e-12,
            "above",
        );
    }

    #[test]
    fn continuous_oob_censor_maps_to_the_na_value() {
        let s = continuous(0.0..=10.0).with_oob(OobPolicy::Censor);
        assert!(
            s.map(&Value::Number(15.0)).key_eq(&Value::Null),
            "censored above"
        );
        assert!(
            s.map(&Value::Number(-5.0)).key_eq(&Value::Null),
            "censored below"
        );
        approx(
            s.map(&Value::Number(5.0)).as_number().unwrap(),
            0.5,
            1e-12,
            "in range maps normally",
        );
        // A configured NA value is what a censored observation takes.
        let s = s.with_na_value(Value::Number(-1.0));
        assert!(s.map(&Value::Number(15.0)).key_eq(&Value::Number(-1.0)));
    }

    #[test]
    fn continuous_oob_squish_clamps_to_the_edges() {
        let s = continuous(0.0..=10.0).with_oob(OobPolicy::Squish);
        approx(
            s.map(&Value::Number(15.0)).as_number().unwrap(),
            1.0,
            1e-12,
            "above clamps high",
        );
        approx(
            s.map(&Value::Number(-5.0)).as_number().unwrap(),
            0.0,
            1e-12,
            "below clamps low",
        );
    }

    #[test]
    fn continuous_with_numeric_range() {
        let s = continuous(0.0..=1.0).range_numbers([2.0, 12.0]);
        approx(
            s.map(&Value::Number(0.0)).as_number().unwrap(),
            2.0,
            1e-12,
            "lo",
        );
        approx(
            s.map(&Value::Number(0.5)).as_number().unwrap(),
            7.0,
            1e-12,
            "mid",
        );
        approx(
            s.map(&Value::Number(1.0)).as_number().unwrap(),
            12.0,
            1e-12,
            "hi",
        );
    }

    #[test]
    fn continuous_with_degenerate_domain() {
        let s = continuous(5.0..=5.0);
        assert_eq!(s.map(&Value::Number(5.0)).as_number(), Some(0.0));
    }

    #[test]
    fn continuous_non_numeric_input_returns_null() {
        let s = continuous(0.0..=10.0);
        assert!(s.map(&Value::Null).is_null());
        assert!(s.map(&Value::String("nope".into())).is_null());
    }

    #[test]
    fn missing_data_maps_to_the_configured_na_value() {
        let grey = Value::Color(crate::color::rgba(0.5, 0.5, 0.5, 1.0));
        let s = continuous(0.0..=10.0)
            .range_colors(vec![
                crate::color::rgba(0.0, 0.0, 0.0, 1.0),
                crate::color::rgba(1.0, 1.0, 1.0, 1.0),
            ])
            .with_na_value(grey.clone());
        assert!(s.map(&Value::Null).key_eq(&grey));
        assert!(s.map(&Value::Number(f64::NAN)).key_eq(&grey));
        // Present data still comes from the range.
        assert!(s
            .map(&Value::Number(10.0))
            .key_eq(&Value::Color(crate::color::rgba(1.0, 1.0, 1.0, 1.0))));
    }

    #[test]
    fn out_of_domain_discrete_input_maps_to_the_na_value() {
        let s = discrete(["a", "b"].map(Value::from))
            .range_strings(vec!["A".into(), "B".into()])
            .with_na_value(Value::from("missing"));
        assert!(s.map(&Value::from("zzz")).key_eq(&Value::from("missing")));
        assert!(s.map(&Value::from("a")).key_eq(&Value::from("A")));
    }

    #[test]
    fn continuous_breaks_use_extended() {
        let s = continuous(0.0..=10.0);
        let bs = s.breaks(5);
        assert!(bs.len() >= 4 && bs.len() <= 7);
        assert!(bs.first().unwrap().key_eq(&Value::Number(0.0)));
        assert!(bs.last().unwrap().key_eq(&Value::Number(10.0)));
    }

    // ── Discrete / Ordinal ──

    #[test]
    fn discrete_band_centres_no_range() {
        let s = discrete(["a", "b", "c"].into_iter().map(Into::into));
        approx(
            s.map(&Value::from("a")).as_number().unwrap(),
            1.0 / 6.0,
            1e-12,
            "a",
        );
        approx(
            s.map(&Value::from("b")).as_number().unwrap(),
            0.5,
            1e-12,
            "b",
        );
        approx(
            s.map(&Value::from("c")).as_number().unwrap(),
            5.0 / 6.0,
            1e-12,
            "c",
        );
    }

    #[test]
    fn discrete_unknown_category_is_null() {
        let s = discrete(["a", "b"].into_iter().map(Into::into));
        assert!(s.map(&Value::from("missing")).is_null());
    }

    #[test]
    fn discrete_band_width() {
        let s = discrete(["a", "b", "c", "d"].into_iter().map(Into::into));
        approx(s.band_width(), 0.25, 1e-12, "1/4");
    }

    #[test]
    fn ordinal_color_round_trip() {
        let red = Color::new([1.0, 0.0, 0.0, 1.0]);
        let green = Color::new([0.0, 1.0, 0.0, 1.0]);
        let blue = Color::new([0.0, 0.0, 1.0, 1.0]);
        let s = ordinal(["A", "B", "C"]).range_colors([red, green, blue]);
        assert_eq!(s.map(&Value::from("A")).as_color(), Some(red));
        assert_eq!(s.map(&Value::from("B")).as_color(), Some(green));
        assert_eq!(s.map(&Value::from("C")).as_color(), Some(blue));
        assert!(s.map(&Value::from("D")).is_null());
    }

    #[test]
    fn ordinal_with_numeric_range_returns_pt() {
        let s = Scale::new(ScaleTypeKind::Ordinal)
            .domain_discrete(["S", "M", "L"].into_iter().map(Into::into))
            .range_numbers([4.0, 8.0, 12.0]);
        assert_eq!(s.map(&Value::from("S")).as_number(), Some(4.0));
        assert_eq!(s.map(&Value::from("L")).as_number(), Some(12.0));
    }

    fn lt_dash_gap(d: f64, g: f64) -> Arc<[LinetypeStep]> {
        Arc::from(vec![LinetypeStep::Dash(d), LinetypeStep::Gap(g)])
    }

    fn lt_solid() -> Arc<[LinetypeStep]> {
        Arc::from(Vec::<LinetypeStep>::new())
    }

    #[test]
    fn discrete_with_linetype_range_steps_by_index() {
        let solid = lt_solid();
        let dashed = lt_dash_gap(8.0, 4.0);
        let dotted = lt_dash_gap(2.0, 3.0);
        let s = discrete(["A", "B", "C"].into_iter().map(Into::into)).range_linetypes([
            solid.clone(),
            dashed.clone(),
            dotted.clone(),
        ]);
        assert!(s
            .map(&Value::from("A"))
            .key_eq(&Value::Linetype(solid.clone())));
        assert!(s
            .map(&Value::from("B"))
            .key_eq(&Value::Linetype(dashed.clone())));
        assert!(s.map(&Value::from("C")).key_eq(&Value::Linetype(dotted)));
        assert!(s.map(&Value::from("D")).is_null());
    }

    #[test]
    fn ordinal_with_linetype_range_steps_by_nearest_index() {
        let solid = lt_solid();
        let dashed = lt_dash_gap(8.0, 4.0);
        let s = ordinal(["L1", "L2", "L3", "L4"]).range_linetypes([solid.clone(), dashed.clone()]);
        assert!(s
            .map(&Value::from("L1"))
            .key_eq(&Value::Linetype(solid.clone())));
        assert!(s.map(&Value::from("L2")).key_eq(&Value::Linetype(solid)));
        assert!(s
            .map(&Value::from("L3"))
            .key_eq(&Value::Linetype(dashed.clone())));
        assert!(s.map(&Value::from("L4")).key_eq(&Value::Linetype(dashed)));
    }

    #[test]
    fn continuous_with_linetype_range_steps() {
        let solid = lt_solid();
        let dashed = lt_dash_gap(8.0, 4.0);
        let dotted = lt_dash_gap(2.0, 3.0);
        let s =
            continuous(0.0..=10.0).range_linetypes([solid.clone(), dashed.clone(), dotted.clone()]);
        assert!(s
            .map(&Value::Number(0.0))
            .key_eq(&Value::Linetype(solid.clone())));
        assert!(s.map(&Value::Number(5.0)).key_eq(&Value::Linetype(dashed)));
        assert!(s.map(&Value::Number(10.0)).key_eq(&Value::Linetype(dotted)));
    }

    #[test]
    fn ordinal_color_interpolates_when_stops_lt_levels() {
        let red = Color::new([1.0, 0.0, 0.0, 1.0]);
        let blue = Color::new([0.0, 0.0, 1.0, 1.0]);
        let s = ordinal(["L1", "L2", "L3", "L4"])
            .range_colors([red, blue])
            .with_color_space(ColorSpace::Srgb);
        assert_eq!(s.map(&Value::from("L1")).as_color(), Some(red));
        assert_eq!(s.map(&Value::from("L4")).as_color(), Some(blue));
        let c2 = s.map(&Value::from("L2")).as_color().unwrap();
        approx(c2.components[0] as f64, 2.0 / 3.0, 1e-5, "L2.r");
        approx(c2.components[2] as f64, 1.0 / 3.0, 1e-5, "L2.b");
        let c3 = s.map(&Value::from("L3")).as_color().unwrap();
        approx(c3.components[0] as f64, 1.0 / 3.0, 1e-5, "L3.r");
        approx(c3.components[2] as f64, 2.0 / 3.0, 1e-5, "L3.b");
    }

    #[test]
    fn ordinal_numeric_interpolates_when_stops_lt_levels() {
        let s = Scale::new(ScaleTypeKind::Ordinal)
            .domain_discrete(["A", "B", "C", "D", "E"].into_iter().map(Into::into))
            .range_numbers([2.0, 10.0]);
        approx(
            s.map(&Value::from("A")).as_number().unwrap(),
            2.0,
            1e-12,
            "A",
        );
        approx(
            s.map(&Value::from("B")).as_number().unwrap(),
            4.0,
            1e-12,
            "B",
        );
        approx(
            s.map(&Value::from("C")).as_number().unwrap(),
            6.0,
            1e-12,
            "C",
        );
        approx(
            s.map(&Value::from("D")).as_number().unwrap(),
            8.0,
            1e-12,
            "D",
        );
        approx(
            s.map(&Value::from("E")).as_number().unwrap(),
            10.0,
            1e-12,
            "E",
        );
    }

    #[test]
    fn continuous_with_color_range() {
        let red = Color::new([1.0, 0.0, 0.0, 1.0]);
        let blue = Color::new([0.0, 0.0, 1.0, 1.0]);
        // sRGB so the channel values read directly as the ramp
        // fraction each input lands on.
        let s = continuous(0.0..=10.0)
            .range_colors([red, blue])
            .with_color_space(ColorSpace::Srgb);
        assert_eq!(s.map(&Value::Number(0.0)).as_color(), Some(red));
        assert_eq!(s.map(&Value::Number(10.0)).as_color(), Some(blue));
        let mid = s.map(&Value::Number(5.0)).as_color().unwrap();
        approx(mid.components[0] as f64, 0.5, 1e-5, "mid.r");
        approx(mid.components[2] as f64, 0.5, 1e-5, "mid.b");
    }

    #[test]
    fn color_range_interpolates_in_oklab_by_default() {
        let red = Color::new([1.0, 0.0, 0.0, 1.0]);
        let blue = Color::new([0.0, 0.0, 1.0, 1.0]);
        let s = continuous(0.0..=10.0).range_colors([red, blue]);
        assert_eq!(s.color_space(), ColorSpace::Oklab);
        // Endpoints still land on their stops exactly, so a palette's
        // extremes survive the round trip through the interpolation space.
        assert_eq!(s.map(&Value::Number(0.0)).as_color(), Some(red));
        assert_eq!(s.map(&Value::Number(10.0)).as_color(), Some(blue));
        // The midpoint departs from the channel average — that departure
        // is the point of interpolating perceptually.
        let mid = s.map(&Value::Number(5.0)).as_color().unwrap();
        assert!(
            (mid.components[0] as f64 - 0.5).abs() > 0.02,
            "oklab midpoint {mid:?} should not be the channel average"
        );
        let srgb_mid = continuous(0.0..=10.0)
            .range_colors([red, blue])
            .with_color_space(ColorSpace::Srgb)
            .map(&Value::Number(5.0))
            .as_color()
            .unwrap();
        assert_ne!(mid, srgb_mid);
    }

    #[test]
    fn color_space_survives_mutation_and_bumps_generation() {
        let mut s = continuous(0.0..=1.0).range_colors([
            Color::new([1.0, 0.0, 0.0, 1.0]),
            Color::new([0.0, 0.0, 1.0, 1.0]),
        ]);
        let before = s.generation();
        s.set_color_space(ColorSpace::Srgb);
        assert_eq!(s.color_space(), ColorSpace::Srgb);
        assert!(s.generation() > before);
    }

    #[test]
    fn colorbars_over_different_spaces_are_not_visually_equivalent() {
        let stops = [
            Color::new([1.0, 0.0, 0.0, 1.0]),
            Color::new([0.0, 0.0, 1.0, 1.0]),
        ];
        let a = continuous(0.0..=1.0).range_colors(stops);
        let b = continuous(0.0..=1.0)
            .range_colors(stops)
            .with_color_space(ColorSpace::Srgb);
        // Same domain and breaks, so the legend rows still collapse …
        assert!(a.legend_equivalent_to(&b));
        // … but the bars they'd draw differ.
        assert!(!a.visual_equivalent_to(&b));
    }

    #[test]
    fn continuous_piecewise_three_stops() {
        let s = continuous(0.0..=1.0).range_numbers([2.0, 8.0, 12.0]);
        approx(
            s.map(&Value::Number(0.0)).as_number().unwrap(),
            2.0,
            1e-12,
            "0",
        );
        approx(
            s.map(&Value::Number(0.25)).as_number().unwrap(),
            5.0,
            1e-12,
            "0.25",
        );
        approx(
            s.map(&Value::Number(0.5)).as_number().unwrap(),
            8.0,
            1e-12,
            "0.5",
        );
        approx(
            s.map(&Value::Number(0.75)).as_number().unwrap(),
            10.0,
            1e-12,
            "0.75",
        );
        approx(
            s.map(&Value::Number(1.0)).as_number().unwrap(),
            12.0,
            1e-12,
            "1",
        );
    }

    #[test]
    fn ordinal_with_matched_stops_is_one_to_one() {
        let s = Scale::new(ScaleTypeKind::Ordinal)
            .domain_discrete(["S", "M", "L"].into_iter().map(Into::into))
            .range_numbers([4.0, 8.0, 12.0]);
        assert_eq!(s.map(&Value::from("S")).as_number(), Some(4.0));
        assert_eq!(s.map(&Value::from("M")).as_number(), Some(8.0));
        assert_eq!(s.map(&Value::from("L")).as_number(), Some(12.0));
    }

    #[test]
    fn discrete_breaks_return_domain() {
        let s = discrete(["a", "b", "c"].into_iter().map(Into::into));
        let bs = s.breaks(0);
        assert_eq!(bs.len(), 3);
        assert!(bs[0].key_eq(&Value::from("a")));
        assert!(bs[2].key_eq(&Value::from("c")));
    }

    // ── Binned ──

    #[test]
    fn binned_map_proportional() {
        let s = binned(0.0..=10.0, vec![0.0, 2.0, 5.0, 10.0]);
        approx(
            s.map(&Value::Number(1.0)).as_number().unwrap(),
            0.1,
            1e-12,
            "bin 0",
        );
        approx(
            s.map(&Value::Number(3.0)).as_number().unwrap(),
            0.35,
            1e-12,
            "bin 1",
        );
        approx(
            s.map(&Value::Number(8.0)).as_number().unwrap(),
            0.75,
            1e-12,
            "bin 2",
        );
        approx(
            s.map(&Value::Number(2.0)).as_number().unwrap(),
            0.35,
            1e-12,
            "boundary",
        );
        approx(
            s.map(&Value::Number(10.0)).as_number().unwrap(),
            0.75,
            1e-12,
            "top",
        );
    }

    #[test]
    fn binned_map_break_lands_on_own_domain_fraction() {
        let s = binned(
            2500.0..=6500.0,
            vec![2500.0, 3500.0, 4500.0, 5500.0, 6500.0],
        );
        let breaks = s.breaks(5);
        let positions: Vec<f64> = breaks
            .iter()
            .map(|b| s.map_break(b).as_number().unwrap())
            .collect();
        for (b, p) in breaks.iter().zip(&positions) {
            let v = b.as_number().unwrap();
            approx(*p, (v - 2500.0) / 4000.0, 1e-12, "edge break position");
        }
        // Distinct edges must not collapse onto each other — mapping them
        // as data would put both 5500 and 6500 at the last bin's centre.
        for (i, a) in positions.iter().enumerate() {
            for b in &positions[i + 1..] {
                assert!((a - b).abs() > 1e-9, "breaks collided at {a}");
            }
        }
    }

    #[test]
    fn map_break_matches_map_off_binned() {
        let c = continuous(0.0..=10.0);
        for v in c.breaks(5) {
            assert!(c.map_break(&v).key_eq(&c.map(&v)), "continuous {v:?}");
        }
        let d = discrete(vec![Value::from("a"), Value::from("b"), Value::from("c")]);
        for v in d.breaks(0) {
            assert!(d.map_break(&v).key_eq(&d.map(&v)), "discrete {v:?}");
        }
    }

    #[test]
    fn binned_band_width_at_per_bin() {
        let s = binned(0.0..=10.0, vec![0.0, 2.0, 5.0, 10.0]);
        approx(s.band_width_at(&Value::Number(1.0)), 0.2, 1e-12, "bin 0");
        approx(s.band_width_at(&Value::Number(3.0)), 0.3, 1e-12, "bin 1");
        approx(s.band_width_at(&Value::Number(8.0)), 0.5, 1e-12, "bin 2");
    }

    #[test]
    fn binned_map_with_offset_uses_per_bin_width() {
        let s = binned(0.0..=10.0, vec![0.0, 2.0, 5.0, 10.0]);
        approx(
            s.map_with_offset(&Value::Number(3.0), 0.5)
                .as_number()
                .unwrap(),
            0.5,
            1e-12,
            "bin 1 right edge",
        );
        approx(
            s.map_with_offset(&Value::Number(8.0), -0.5)
                .as_number()
                .unwrap(),
            0.5,
            1e-12,
            "bin 2 left edge",
        );
    }

    #[test]
    fn binned_out_of_range_is_null() {
        let s = binned(0.0..=10.0, vec![0.0, 5.0, 10.0]);
        assert!(s.map(&Value::Number(-1.0)).is_null());
        assert!(s.map(&Value::Number(11.0)).is_null());
    }

    #[test]
    fn binned_without_bins_is_null() {
        let s = Scale::new(ScaleTypeKind::Binned).domain_continuous(0.0, 10.0);
        assert!(s.map(&Value::Number(5.0)).is_null());
        assert!(s.breaks(5).is_empty());
        approx(s.band_width(), 0.0, 1e-12, "no bins");
    }

    #[test]
    fn binned_color_range_indexes_by_bin() {
        let red = Color::new([1.0, 0.0, 0.0, 1.0]);
        let green = Color::new([0.0, 1.0, 0.0, 1.0]);
        let blue = Color::new([0.0, 0.0, 1.0, 1.0]);
        let s = binned(0.0..=30.0, vec![0.0, 10.0, 20.0, 30.0]).range_colors([red, green, blue]);
        assert_eq!(s.map(&Value::Number(5.0)).as_color(), Some(red));
        assert_eq!(s.map(&Value::Number(15.0)).as_color(), Some(green));
        assert_eq!(s.map(&Value::Number(25.0)).as_color(), Some(blue));
        // A palette doesn't disturb the bin definition.
        let bs = s.breaks(5);
        assert_eq!(bs.len(), 4);
        assert!(bs[1].key_eq(&Value::Number(10.0)));
        approx(s.band_width(), 1.0 / 3.0, 1e-12, "3 bins");
    }

    #[test]
    fn binned_numeric_range_is_a_per_bin_palette() {
        let s = binned(0.0..=30.0, vec![0.0, 10.0, 20.0, 30.0]).range_numbers([1.0, 3.0, 5.0]);
        approx(
            s.map(&Value::Number(5.0)).as_number().unwrap(),
            1.0,
            1e-12,
            "bin 0",
        );
        approx(
            s.map(&Value::Number(15.0)).as_number().unwrap(),
            3.0,
            1e-12,
            "bin 1",
        );
        approx(
            s.map(&Value::Number(25.0)).as_number().unwrap(),
            5.0,
            1e-12,
            "bin 2",
        );
    }

    #[test]
    fn binned_color_range_interpolates_when_stops_lt_bins() {
        let red = Color::new([1.0, 0.0, 0.0, 1.0]);
        let blue = Color::new([0.0, 0.0, 1.0, 1.0]);
        let s = binned(0.0..=40.0, vec![0.0, 10.0, 20.0, 30.0, 40.0])
            .range_colors([red, blue])
            .with_color_space(ColorSpace::Srgb);
        assert_eq!(s.map(&Value::Number(5.0)).as_color(), Some(red));
        assert_eq!(s.map(&Value::Number(35.0)).as_color(), Some(blue));
        let c2 = s.map(&Value::Number(15.0)).as_color().unwrap();
        approx(c2.components[0] as f64, 2.0 / 3.0, 1e-5, "bin 1 r");
        approx(c2.components[2] as f64, 1.0 / 3.0, 1e-5, "bin 1 b");
    }

    #[test]
    fn binned_linetype_range_indexes_by_bin() {
        let solid = lt_solid();
        let dashed = lt_dash_gap(8.0, 4.0);
        let dotted = lt_dash_gap(2.0, 3.0);
        let s = binned(0.0..=30.0, vec![0.0, 10.0, 20.0, 30.0]).range_linetypes([
            solid.clone(),
            dashed.clone(),
            dotted.clone(),
        ]);
        assert!(s
            .map(&Value::Number(5.0))
            .key_eq(&Value::Linetype(solid.clone())));
        assert!(s.map(&Value::Number(15.0)).key_eq(&Value::Linetype(dashed)));
        assert!(s.map(&Value::Number(25.0)).key_eq(&Value::Linetype(dotted)));
    }

    #[test]
    fn binned_palette_keeps_positional_band_offsets() {
        let red = Color::new([1.0, 0.0, 0.0, 1.0]);
        let blue = Color::new([0.0, 0.0, 1.0, 1.0]);
        let s = binned(0.0..=10.0, vec![0.0, 2.0, 5.0, 10.0]).range_colors([red, blue]);
        approx(s.band_width_at(&Value::Number(3.0)), 0.3, 1e-12, "bin 1");
        // A Color output has no numeric offset to apply — it passes through.
        assert_eq!(
            s.map_with_offset(&Value::Number(3.0), 0.5).as_color(),
            s.map(&Value::Number(3.0)).as_color()
        );
    }

    #[test]
    fn binned_legend_equivalence_distinguishes_bin_edges() {
        let a = binned(0.0..=30.0, vec![0.0, 10.0, 20.0, 30.0]);
        let b = binned(0.0..=30.0, vec![0.0, 15.0, 30.0]);
        assert!(!a.legend_equivalent_to(&b));
        let c = binned(0.0..=30.0, vec![0.0, 10.0, 20.0, 30.0])
            .range_colors([Color::new([1.0, 0.0, 0.0, 1.0])]);
        assert!(a.legend_equivalent_to(&c));
    }

    // ── Direction ──

    #[test]
    fn reversed_continuous_mirrors_the_fraction() {
        let s = continuous(0.0..=10.0).with_direction(Direction::Reversed);
        approx(
            s.map(&Value::Number(0.0)).as_number().unwrap(),
            1.0,
            1e-12,
            "lo",
        );
        approx(
            s.map(&Value::Number(2.5)).as_number().unwrap(),
            0.75,
            1e-12,
            "quarter",
        );
        approx(
            s.map(&Value::Number(10.0)).as_number().unwrap(),
            0.0,
            1e-12,
            "hi",
        );
    }

    #[test]
    fn reversed_continuous_walks_its_palette_backwards() {
        let red = Color::new([1.0, 0.0, 0.0, 1.0]);
        let blue = Color::new([0.0, 0.0, 1.0, 1.0]);
        let s = continuous(0.0..=10.0)
            .range_colors([red, blue])
            .with_direction(Direction::Reversed);
        assert_eq!(s.map(&Value::Number(0.0)).as_color(), Some(blue));
        assert_eq!(s.map(&Value::Number(10.0)).as_color(), Some(red));
    }

    #[test]
    fn reversed_continuous_composes_with_a_transform() {
        let s = continuous(1.0..=1000.0)
            .with_transform(TransformKind::Log10)
            .with_direction(Direction::Reversed);
        approx(
            s.map(&Value::Number(10.0)).as_number().unwrap(),
            2.0 / 3.0,
            1e-12,
            "one decade up, from the far end",
        );
    }

    #[test]
    fn reversed_scale_keeps_its_break_values() {
        let fwd = continuous(0.0..=10.0);
        let rev = continuous(0.0..=10.0).with_direction(Direction::Reversed);
        let (a, b) = (fwd.breaks(5), rev.breaks(5));
        assert_eq!(a.len(), b.len());
        for (x, y) in a.iter().zip(&b) {
            assert!(x.key_eq(y), "break values differ: {x:?} vs {y:?}");
        }
        // Only where they land changes.
        for v in &a {
            approx(
                rev.map_break(v).as_number().unwrap(),
                1.0 - fwd.map_break(v).as_number().unwrap(),
                1e-12,
                "mirrored break position",
            );
        }
    }

    #[test]
    fn reversed_discrete_mirrors_bands_and_palette() {
        let levels = vec![Value::from("a"), Value::from("b"), Value::from("c")];
        let s = discrete(levels.clone()).with_direction(Direction::Reversed);
        approx(
            s.map(&levels[0]).as_number().unwrap(),
            5.0 / 6.0,
            1e-12,
            "first",
        );
        approx(
            s.map(&levels[2]).as_number().unwrap(),
            1.0 / 6.0,
            1e-12,
            "last",
        );

        let red = Color::new([1.0, 0.0, 0.0, 1.0]);
        let green = Color::new([0.0, 1.0, 0.0, 1.0]);
        let blue = Color::new([0.0, 0.0, 1.0, 1.0]);
        let c = discrete(levels.clone())
            .range_colors([red, green, blue])
            .with_direction(Direction::Reversed);
        assert_eq!(c.map(&levels[0]).as_color(), Some(blue));
        assert_eq!(c.map(&levels[2]).as_color(), Some(red));
    }

    #[test]
    fn reversed_ordinal_mirrors_the_gradient() {
        let s = ordinal(["a", "b", "c"])
            .range_numbers([2.0, 12.0])
            .with_direction(Direction::Reversed);
        approx(
            s.map(&Value::from("a")).as_number().unwrap(),
            12.0,
            1e-12,
            "first",
        );
        approx(
            s.map(&Value::from("b")).as_number().unwrap(),
            7.0,
            1e-12,
            "middle",
        );
        approx(
            s.map(&Value::from("c")).as_number().unwrap(),
            2.0,
            1e-12,
            "last",
        );
    }

    #[test]
    fn reversed_binned_position_mirrors_bin_centres() {
        let s = binned(0.0..=10.0, vec![0.0, 2.0, 5.0, 10.0]).with_direction(Direction::Reversed);
        // Uneven bins keep their proportional widths, measured from the
        // far end of the panel.
        approx(
            s.map(&Value::Number(1.0)).as_number().unwrap(),
            0.9,
            1e-12,
            "bin 0",
        );
        approx(
            s.map(&Value::Number(3.0)).as_number().unwrap(),
            0.65,
            1e-12,
            "bin 1",
        );
        approx(
            s.map(&Value::Number(8.0)).as_number().unwrap(),
            0.25,
            1e-12,
            "bin 2",
        );
        approx(
            s.band_width_at(&Value::Number(3.0)),
            0.3,
            1e-12,
            "band width is unsigned",
        );
    }

    #[test]
    fn reversed_binned_palette_counts_from_the_far_end() {
        let red = Color::new([1.0, 0.0, 0.0, 1.0]);
        let green = Color::new([0.0, 1.0, 0.0, 1.0]);
        let blue = Color::new([0.0, 0.0, 1.0, 1.0]);
        let s = binned(0.0..=30.0, vec![0.0, 10.0, 20.0, 30.0])
            .range_colors([red, green, blue])
            .with_direction(Direction::Reversed);
        assert_eq!(s.map(&Value::Number(5.0)).as_color(), Some(blue));
        assert_eq!(s.map(&Value::Number(15.0)).as_color(), Some(green));
        assert_eq!(s.map(&Value::Number(25.0)).as_color(), Some(red));
    }

    #[test]
    fn reversed_binned_breaks_stay_with_the_bins_they_bound() {
        let s = binned(0.0..=10.0, vec![0.0, 2.0, 5.0, 10.0]).with_direction(Direction::Reversed);
        let positions: Vec<f64> = s
            .breaks(5)
            .iter()
            .map(|b| s.map_break(b).as_number().unwrap())
            .collect();
        assert_eq!(positions, vec![1.0, 0.8, 0.5, 0.0]);
    }

    #[test]
    fn reversed_band_offset_points_the_other_way() {
        // The offset stays anchored to the domain: +0.5 still reaches the
        // edge shared with the next category / bin, which is now the
        // lower panel fraction.
        let d = discrete(vec![Value::from("a"), Value::from("b"), Value::from("c")])
            .with_direction(Direction::Reversed);
        approx(
            d.map_with_offset(&Value::from("a"), 0.5)
                .as_number()
                .unwrap(),
            2.0 / 3.0,
            1e-12,
            "a's upper edge",
        );
        let b = binned(0.0..=10.0, vec![0.0, 2.0, 5.0, 10.0]).with_direction(Direction::Reversed);
        approx(
            b.map_with_offset(&Value::Number(3.0), 0.5)
                .as_number()
                .unwrap(),
            0.5,
            1e-12,
            "bin 1's upper edge",
        );
    }

    #[test]
    fn identity_ignores_direction() {
        let s = identity().with_direction(Direction::Reversed);
        assert!(s.map(&Value::Number(3.0)).key_eq(&Value::Number(3.0)));
    }

    #[test]
    fn direction_is_part_of_a_scale_visual_but_not_its_legend_layout() {
        let stops = [
            Color::new([1.0, 0.0, 0.0, 1.0]),
            Color::new([0.0, 0.0, 1.0, 1.0]),
        ];
        let fwd = continuous(0.0..=10.0).range_colors(stops);
        let rev = continuous(0.0..=10.0)
            .range_colors(stops)
            .with_direction(Direction::Reversed);
        assert!(
            fwd.legend_equivalent_to(&rev),
            "same domain, same rows, same labels"
        );
        assert!(
            !fwd.visual_equivalent_to(&rev),
            "a mirrored ramp is a different bar"
        );
    }

    #[test]
    fn direction_bumps_the_generation_counter() {
        let mut s = continuous(0.0..=1.0);
        let before = s.generation();
        s.set_direction(Direction::Reversed);
        assert!(s.generation() > before);
    }

    // ── Descending domains ──

    #[test]
    fn descending_domain_still_generates_breaks() {
        // Reversal is `Direction`'s job, but a domain written backwards
        // must still tick — every algorithm past the linear one bails on
        // `min >= max`, so the endpoints are ordered on the way in.
        assert!(!continuous(100.0..=0.0).breaks(5).is_empty(), "linear");
        assert!(
            !continuous(1000.0..=1.0)
                .with_transform(TransformKind::Log10)
                .breaks(5)
                .is_empty(),
            "log10"
        );
        assert!(
            !continuous(100.0..=0.0)
                .with_transform(TransformKind::Sqrt)
                .breaks(5)
                .is_empty(),
            "sqrt"
        );
        assert!(
            !continuous(100.0..=-100.0)
                .with_transform(TransformKind::Asinh)
                .breaks(5)
                .is_empty(),
            "asinh"
        );
        assert!(
            !temporal(Date(20000)..=Date(19000)).breaks(5).is_empty(),
            "date"
        );
        assert!(
            !continuous(100.0..=0.0).minor_breaks(5).is_empty(),
            "linear minors"
        );
    }

    // ── Identity ──

    #[test]
    fn identity_passes_through() {
        let s = identity();
        let c = Color::new([0.5, 0.5, 0.5, 1.0]);
        assert_eq!(s.map(&Value::Number(42.0)).as_number(), Some(42.0));
        assert_eq!(s.map(&Value::Color(c)).as_color(), Some(c));
        assert!(s.map(&Value::from("hi")).key_eq(&Value::from("hi")));
    }

    #[test]
    fn identity_passes_color_through() {
        let s = identity();
        let c = Color::new([0.25, 0.5, 0.75, 1.0]);
        assert_eq!(s.map(&Value::Color(c)).as_color(), Some(c));
    }

    // ── Temporal ──

    #[test]
    fn continuous_dates_maps_via_days() {
        let s = continuous(Date::from_ymd(2024, 1, 1)..=Date::from_ymd(2024, 12, 31));
        let mid = Date::from_ymd(2024, 7, 1);
        let frac = s.map(&Value::Date(mid.to_days())).as_number().unwrap();
        assert!(frac > 0.0 && frac < 1.0, "mid-year frac was {frac}");
    }

    #[test]
    fn temporal_format_dates() {
        let s = continuous(Date::from_ymd(2024, 1, 1)..=Date::from_ymd(2024, 12, 31));
        assert_eq!(
            s.format(&Value::Date(Date::from_ymd(2024, 1, 15).to_days())),
            "2024-01-15"
        );
    }

    #[test]
    fn temporal_format_datetime() {
        let s = continuous(
            DateTime::from_ymd_hms_micros(2024, 1, 1, 0, 0, 0, 0)
                ..=DateTime::from_ymd_hms_micros(2024, 12, 31, 23, 59, 59, 0),
        );
        let dt = DateTime::from_ymd_hms_micros(2024, 6, 15, 12, 34, 56, 0);
        assert_eq!(
            s.format(&Value::DateTime(dt.to_micros())),
            "2024-06-15 12:34:56"
        );
    }

    #[test]
    fn temporal_format_time_sub_second() {
        // Time is now stored as nanoseconds; Value::Time(ns) is the raw
        // ns count. `from_hms_micros` is a μs-input convenience that
        // promotes to ns internally.
        let s = continuous(
            Time::from_hms_micros(0, 0, 0, 0)..=Time::from_hms_micros(23, 59, 59, 999_999),
        );
        let t = Time::from_hms_micros(7, 8, 9, 123_000);
        assert_eq!(s.format(&Value::Time(t.to_nanos())), "07:08:09.123000");
        let t_exact = Time::from_hms_micros(7, 8, 9, 0);
        assert_eq!(s.format(&Value::Time(t_exact.to_nanos())), "07:08:09");

        // ns-input constructor: 7:08:09 + 456 ns sub-second.
        let t_ns = Time::from_hms_nanos(7, 8, 9, 456_000_000);
        assert_eq!(s.format(&Value::Time(t_ns.to_nanos())), "07:08:09.456000");
    }

    #[test]
    fn binned_accepts_temporal_domain() {
        let start = Date::from_ymd(2024, 1, 1);
        let end = Date::from_ymd(2024, 12, 31);
        let q1 = Date::from_ymd(2024, 4, 1).to_days() as f64;
        let q2 = Date::from_ymd(2024, 7, 1).to_days() as f64;
        let q3 = Date::from_ymd(2024, 10, 1).to_days() as f64;
        let s = binned(
            start..=end,
            vec![start.to_days() as f64, q1, q2, q3, end.to_days() as f64],
        );
        let start_f = start.to_days() as f64;
        let end_f = end.to_days() as f64;
        let span = end_f - start_f;
        let expected = ((start_f + q1) * 0.5 - start_f) / span;

        let jan = Date::from_ymd(2024, 1, 15).to_days() as f64;
        let frac = s.map(&Value::Date(jan as i32)).as_number().unwrap();
        approx(frac, expected, 1e-12, "jan in bin 0 (proportional)");
    }

    #[test]
    fn temporal_format_duration() {
        // Default rendering is bare seconds; a composite span is a
        // template away.
        let s = identity();
        assert_eq!(s.format(&Value::Duration(45 * 1_000_000)), "45");

        let mut spec = LabelSpec::new();
        spec.set_template("{:duration}");
        let s = identity().with_labels(spec);
        assert_eq!(
            s.format(&Value::Duration(
                3 * 3600 * 1_000_000 + 25 * 60 * 1_000_000 + 12 * 1_000_000
            )),
            // Composite spans carry the two largest units.
            "3h 25m"
        );
        assert_eq!(
            s.format(&Value::Duration(-90 * 1_000_000)),
            "\u{2212}1m 30s"
        );
    }

    // ── Generation counter ──

    #[test]
    fn mutation_bumps_generation() {
        let mut s = continuous(0.0..=10.0);
        let g0 = s.generation();
        s.set_domain_continuous(0.0, 20.0);
        let g1 = s.generation();
        assert!(g1 > g0);
        s.set_range_numbers(vec![0.0, 1.0]);
        let g2 = s.generation();
        assert!(g2 > g1);
    }

    #[test]
    fn builder_chaining_does_not_bump_generation() {
        let s = continuous(0.0..=10.0)
            .range_numbers([0.0, 1.0])
            .with_transform(TransformKind::Identity);
        assert_eq!(s.generation(), 0);
    }

    // ── Auto-fit from data ──

    #[test]
    fn continuous_from_data_fits_numeric_extent() {
        let col: DataColumn = vec![1.0_f64, 3.5, -2.0, 7.0].into();
        let s = continuous_from_data(&col);
        match s.input_range() {
            Some(InputRange::Continuous { min, max }) => {
                approx(*min, -2.0, 1e-12, "min");
                approx(*max, 7.0, 1e-12, "max");
            }
            _ => panic!("expected Continuous input range"),
        }
    }

    #[test]
    fn continuous_from_data_empty_unconfigured() {
        let col: DataColumn = DataColumn::F64(vec![]);
        let s = continuous_from_data(&col);
        assert!(s.input_range().is_none());
    }

    // ── Transform-aware breaks ──

    #[test]
    fn log10_scale_breaks_emit_decade_powers() {
        let s = continuous(1.0..=1000.0).with_transform(TransformKind::Log10);
        let bs = s.breaks(5);
        let nums: Vec<f64> = bs.iter().filter_map(|v| v.as_number()).collect();
        for v in [1.0, 10.0, 100.0, 1000.0] {
            assert!(nums.contains(&v), "{nums:?} missing {v}");
        }
    }

    #[test]
    fn log10_scale_minor_breaks_emit_2_to_9() {
        let s = continuous(1.0..=10.0).with_transform(TransformKind::Log10);
        let m = s.minor_breaks(5);
        let nums: Vec<f64> = m.iter().filter_map(|v| v.as_number()).collect();
        for v in [2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0] {
            assert!(nums.contains(&v), "{nums:?} missing {v}");
        }
    }

    #[test]
    fn log10_scale_maps_decade_to_normalised_third() {
        // Log10 maps 1, 10, 100, 1000 to 0, 1/3, 2/3, 1 in normalised
        // panel space.
        let s = continuous(1.0..=1000.0).with_transform(TransformKind::Log10);
        approx(
            s.map(&Value::Number(1.0)).as_number().unwrap(),
            0.0,
            1e-9,
            "1",
        );
        approx(
            s.map(&Value::Number(10.0)).as_number().unwrap(),
            1.0 / 3.0,
            1e-9,
            "10",
        );
        approx(
            s.map(&Value::Number(100.0)).as_number().unwrap(),
            2.0 / 3.0,
            1e-9,
            "100",
        );
        approx(
            s.map(&Value::Number(1000.0)).as_number().unwrap(),
            1.0,
            1e-9,
            "1000",
        );
    }

    #[test]
    fn sqrt_scale_compresses_high_values() {
        let s = continuous(0.0..=100.0).with_transform(TransformKind::Sqrt);
        // Sqrt(50) / Sqrt(100) ≈ 0.707, not 0.5 like linear.
        approx(
            s.map(&Value::Number(50.0)).as_number().unwrap(),
            (50f64.sqrt()) / 10.0,
            1e-9,
            "50",
        );
    }

    #[test]
    fn sqrt_scale_minor_breaks_are_linear_midpoints() {
        let s = continuous(0.0..=100.0).with_transform(TransformKind::Sqrt);
        let m = s.minor_breaks(5);
        // Identity / sqrt / other use the linear midpoint algorithm: one
        // minor per consecutive-major interval.
        let majors = s.breaks(5);
        if majors.len() >= 2 {
            assert_eq!(m.len(), majors.len() - 1);
        }
    }

    #[test]
    fn identity_transform_breaks_match_extended() {
        // Default transform (Identity) on a continuous scale still uses
        // the Wilkinson Extended algorithm — no behavioural change from
        let s = continuous(0.0..=10.0);
        let bs = s.breaks(5);
        let nums: Vec<f64> = bs.iter().filter_map(|v| v.as_number()).collect();
        // Should include 0 and 10, with evenly-spaced steps in between.
        assert!(nums.first() == Some(&0.0));
        assert!(nums.last() == Some(&10.0));
    }

    #[test]
    fn identity_transform_minor_breaks_are_midpoints() {
        let s = continuous(0.0..=10.0);
        let majors = s.breaks(5);
        let minors = s.minor_breaks(5);
        if majors.len() >= 2 {
            assert_eq!(minors.len(), majors.len() - 1);
        }
    }

    #[test]
    fn asinh_scale_handles_negative_domain() {
        let s = continuous(-10.0..=10.0).with_transform(TransformKind::Asinh);
        // map(0) should be the midpoint.
        approx(
            s.map(&Value::Number(0.0)).as_number().unwrap(),
            0.5,
            1e-9,
            "asinh midpoint",
        );
        // Negative values map to fractions < 0.5; positive > 0.5.
        assert!(s.map(&Value::Number(-1.0)).as_number().unwrap() < 0.5);
        assert!(s.map(&Value::Number(1.0)).as_number().unwrap() > 0.5);
    }

    #[test]
    fn discrete_scale_has_no_minor_breaks() {
        let s = discrete(["a", "b", "c"].into_iter().map(Into::into));
        assert!(s.minor_breaks(5).is_empty());
    }

    #[test]
    fn pseudo_log10_can_be_constructed() {
        let s = continuous(0.1..=1000.0).with_transform(TransformKind::PseudoLog10);
        let bs = s.breaks(5);
        assert!(!bs.is_empty());
    }

    // ── Calendar-aware temporal ──

    #[test]
    fn temporal_date_year_span_emits_year_starts() {
        // 5-year span → ticks at Jan 1 of each year.
        let s = temporal(Date::from_ymd(2020, 1, 1)..=Date::from_ymd(2024, 12, 31));
        let bs = s.breaks(5);
        let dates: Vec<(i32, u8, u8)> = bs
            .iter()
            .filter_map(|v| {
                if let Value::Date(d) = v {
                    Some(Date::from_days(*d).to_ymd())
                } else {
                    None
                }
            })
            .collect();
        // All ticks should be Jan 1 of some year inside the span.
        for (_, m, d) in &dates {
            assert_eq!(*m, 1, "month != 1: {dates:?}");
            assert_eq!(*d, 1, "day != 1: {dates:?}");
        }
        // Should include at least 2021-01-01 and 2024-01-01.
        assert!(dates.iter().any(|(y, _, _)| *y == 2021));
        assert!(dates.iter().any(|(y, _, _)| *y == 2024));
    }

    #[test]
    fn temporal_date_six_month_span_emits_month_starts() {
        let s = temporal(Date::from_ymd(2024, 3, 15)..=Date::from_ymd(2024, 9, 15));
        let bs = s.breaks(5);
        let dates: Vec<(i32, u8, u8)> = bs
            .iter()
            .filter_map(|v| match v {
                Value::Date(d) => Some(Date::from_days(*d).to_ymd()),
                _ => None,
            })
            .collect();
        assert!(!dates.is_empty());
        // All ticks should be on day 1 of some month.
        for (_, _, d) in &dates {
            assert_eq!(*d, 1, "month-start tick has day {d}: {dates:?}");
        }
    }

    #[test]
    fn temporal_date_ten_day_span_emits_day_ticks() {
        let s = temporal(Date::from_ymd(2024, 6, 1)..=Date::from_ymd(2024, 6, 10));
        let bs = s.breaks(5);
        // 10 days → expect every day (Day-level enumeration) or at
        // least multiple unique day ticks.
        assert!(bs.len() >= 5, "expected ~10 day ticks, got {}", bs.len());
        // All variants should be Value::Date.
        assert!(bs.iter().all(|v| matches!(v, Value::Date(_))));
    }

    #[test]
    fn temporal_breaks_return_date_variant_not_number() {
        // The default label relies on the Date variant to render as
        // YYYY-MM-DD; if breaks come back as Value::Number the labels
        // render as raw day numbers.
        let s = temporal(Date::from_ymd(2024, 1, 1)..=Date::from_ymd(2024, 12, 31));
        for v in s.breaks(5) {
            assert!(matches!(v, Value::Date(_)), "{v:?} is not Date");
        }
    }

    #[test]
    fn temporal_minor_breaks_subdivide_majors() {
        // Year-spaced majors → quarter-spaced minors.
        let s = temporal(Date::from_ymd(2020, 1, 1)..=Date::from_ymd(2024, 12, 31));
        let minors = s.minor_breaks(5);
        let minor_dates: Vec<(i32, u8, u8)> = minors
            .iter()
            .filter_map(|v| match v {
                Value::Date(d) => Some(Date::from_days(*d).to_ymd()),
                _ => None,
            })
            .collect();
        // Quarter starts are Jan, Apr, Jul, Oct.
        for (_, m, d) in &minor_dates {
            assert_eq!(*d, 1, "quarter minor has day {d}: {minor_dates:?}");
            assert!(
                [1, 4, 7, 10].contains(m),
                "month {m} not a quarter start: {minor_dates:?}"
            );
        }
        // Minor ticks should NOT coincide with the major Jan-1 ticks.
        // (Quarter minors at Apr/Jul/Oct only — Jan is already a major.)
        for (_, m, _) in &minor_dates {
            assert_ne!(*m, 1, "minor coincides with major Jan 1");
        }
    }

    #[test]
    fn temporal_datetime_year_span_emits_year_starts() {
        let start = DateTime::from_ymd_hms_micros(2020, 1, 1, 0, 0, 0, 0);
        let end = DateTime::from_ymd_hms_micros(2024, 12, 31, 23, 59, 59, 0);
        let s = temporal(start..=end);
        let bs = s.breaks(5);
        assert!(!bs.is_empty());
        // All variants should be Value::DateTime.
        assert!(bs.iter().all(|v| matches!(v, Value::DateTime(_))));
        // Each tick should be at midnight UTC (so the sub-day μs are
        // multiples of DAY_US).
        for v in &bs {
            if let Value::DateTime(us) = v {
                let day_us = 86_400_000_000_i64;
                assert_eq!(us % day_us, 0, "tick not at midnight: {us}");
            }
        }
    }

    #[test]
    fn temporal_continuous_with_date_endpoints_still_works_numerically() {
        // The plain path: scale::continuous(Date..=Date) — keeps
        // numeric breaks (Value::Number containing days).
        let s = continuous(Date::from_ymd(2024, 1, 1)..=Date::from_ymd(2024, 12, 31));
        let bs = s.breaks(5);
        // Expect Value::Number, not Value::Date.
        assert!(
            bs.iter().all(|v| matches!(v, Value::Number(_))),
            "continuous-with-date-endpoints should produce numeric breaks: {bs:?}"
        );
    }

    #[test]
    fn temporal_scale_map_is_continuous_linear() {
        let s = temporal(Date::from_ymd(2024, 1, 1)..=Date::from_ymd(2024, 12, 31));
        // Midpoint should land near 0.5.
        let mid = Date::from_ymd(2024, 7, 2);
        let frac = s.map(&Value::Date(mid.to_days())).as_number().unwrap();
        assert!((0.4..=0.6).contains(&frac), "frac was {frac}");
    }

    #[test]
    fn temporal_panics_on_non_temporal_endpoint() {
        let result = std::panic::catch_unwind(|| {
            // f64 isn't temporal — should panic.
            let _ = temporal(0.0_f64..=10.0_f64);
        });
        assert!(result.is_err(), "expected panic on non-temporal endpoint");
    }

    // ── Default number rendering ──

    #[test]
    fn default_numbers_render_shortest_round_trip_with_a_unicode_minus() {
        let s = identity();
        assert_eq!(s.format(&Value::Number(1.0)), "1");
        assert_eq!(s.format(&Value::Number(1.5)), "1.5");
        assert_eq!(s.format(&Value::Number(0.0)), "0");
        assert_eq!(s.format(&Value::Number(0.123456789)), "0.123456789");
        // Accumulated float error is snapped away before printing.
        assert_eq!(s.format(&Value::Number(0.1 + 0.2)), "0.3");
        // Labels are presentation: U+2212, not a hyphen.
        assert_eq!(s.format(&Value::Number(-2.5)), "\u{2212}2.5");
        // Non-finite values pass through.
        assert_eq!(s.format(&Value::Number(f64::INFINITY)), "inf");
        assert_eq!(s.format(&Value::Number(f64::NEG_INFINITY)), "\u{2212}inf");
        assert_eq!(s.format(&Value::Number(f64::NAN)), "NaN");
    }

    // ── Bin-edge validation ──

    #[test]
    fn try_with_bins_accepts_a_well_formed_ladder() {
        let s = Scale::new(ScaleTypeKind::Binned)
            .try_with_bins([0.0, 1.0, 2.0])
            .expect("strictly increasing finite edges");
        assert_eq!(s.bins(), Some(&[0.0, 1.0, 2.0][..]));
    }

    #[test]
    fn try_with_bins_rejects_fewer_than_two_edges() {
        assert_eq!(
            Scale::new(ScaleTypeKind::Binned).try_with_bins([1.0]).err(),
            Some(BinEdgeError::TooFew { found: 1 })
        );
    }

    #[test]
    fn try_with_bins_rejects_a_non_finite_edge() {
        assert_eq!(
            Scale::new(ScaleTypeKind::Binned)
                .try_with_bins([0.0, f64::NAN, 2.0])
                .err()
                .map(|e| matches!(e, BinEdgeError::NotFinite { index: 1, .. })),
            Some(true)
        );
    }

    #[test]
    fn try_with_bins_rejects_edges_that_do_not_increase() {
        let err = Scale::new(ScaleTypeKind::Binned)
            .try_with_bins([0.0, 2.0, 2.0])
            .expect_err("equal adjacent edges are not strictly increasing");
        assert!(matches!(
            err,
            BinEdgeError::NotIncreasing {
                index: 2,
                previous_index: 1,
                ..
            }
        ));
    }

    #[test]
    fn try_set_bins_leaves_the_existing_ladder_on_error() {
        let mut s = Scale::new(ScaleTypeKind::Binned).with_bins([0.0, 1.0]);
        assert!(s.try_set_bins(vec![5.0]).is_err());
        assert_eq!(s.bins(), Some(&[0.0, 1.0][..]));
    }

    // ── Explicit break overrides ──

    #[test]
    fn explicit_breaks_pin_positions() {
        let s = continuous(0.0..=100.0).with_breaks(vec![
            Value::Number(25.0),
            Value::Number(50.0),
            Value::Number(75.0),
        ]);
        let bs = s.breaks(5);
        let nums: Vec<f64> = bs.iter().filter_map(|v| v.as_number()).collect();
        assert_eq!(nums, vec![25.0, 50.0, 75.0]);
    }

    #[test]
    fn labeled_breaks_pin_labels() {
        let s = continuous(0.0..=1.0).with_breaks_labeled(vec![
            (Value::Number(0.0), "low".to_string()),
            (Value::Number(1.0), "high".to_string()),
        ]);
        assert_eq!(s.format(&Value::Number(0.0)), "low");
        assert_eq!(s.format(&Value::Number(1.0)), "high");
        // Unlisted values fall through to the label spec / default.
        assert_eq!(s.format(&Value::Number(0.5)), "0.5");
    }

    #[test]
    fn labeled_breaks_take_priority_over_the_label_spec() {
        let mut spec = LabelSpec::new();
        spec.set_template("FORMATTED {}");
        let s = continuous(0.0..=1.0)
            .with_labels(spec)
            .with_breaks_labeled(vec![(Value::Number(0.5), "MID".to_string())]);
        assert_eq!(s.format(&Value::Number(0.5)), "MID");
        // Outside the labeled set, the template wins.
        assert_eq!(s.format(&Value::Number(0.7)), "FORMATTED 0.7");
    }

    #[test]
    fn clear_breaks_reverts_to_auto() {
        let mut s = continuous(0.0..=10.0).with_breaks(vec![Value::Number(5.0)]);
        assert_eq!(s.breaks(5).len(), 1);
        s.clear_breaks();
        let bs = s.breaks(5);
        assert!(bs.len() > 1, "expected automatic breaks after clear");
    }

    // ── Interval break overrides ──

    #[test]
    fn numeric_interval_emits_aligned_multiples() {
        let s = continuous(0.5..=12.0).with_interval(2.0);
        let bs = s.breaks(0);
        let nums: Vec<f64> = bs.iter().filter_map(|v| v.as_number()).collect();
        assert_eq!(nums, vec![2.0, 4.0, 6.0, 8.0, 10.0, 12.0]);
    }

    #[test]
    fn numeric_interval_handles_negative_domain() {
        let s = continuous(-5.0..=5.0).with_interval(2.5);
        let bs = s.breaks(0);
        let nums: Vec<f64> = bs.iter().filter_map(|v| v.as_number()).collect();
        assert_eq!(nums, vec![-5.0, -2.5, 0.0, 2.5, 5.0]);
    }

    #[test]
    fn numeric_interval_falls_back_on_discrete() {
        let s = discrete(["a", "b", "c"].into_iter().map(Into::into)).with_interval(1.0);
        let bs = s.breaks(0);
        // NumericInterval is meaningless on Discrete — falls back to
        // the automatic discrete_breaks (full domain).
        assert_eq!(bs.len(), 3);
    }

    #[test]
    fn temporal_interval_emits_calendar_aligned_ticks() {
        let s = temporal(Date::from_ymd(2024, 1, 1)..=Date::from_ymd(2024, 3, 31))
            .with_temporal_interval(TemporalInterval::new(2, CalendarUnit::Week));
        let bs = s.breaks(0);
        // Every tick should be a Date variant aligned to the start of a
        // calendar week (Monday in our convention).
        assert!(!bs.is_empty(), "expected biweekly ticks in the span");
        for v in &bs {
            assert!(matches!(v, Value::Date(_)), "{v:?} is not Date");
        }
    }

    #[test]
    fn temporal_interval_falls_back_on_numeric_scale() {
        // TemporalInterval on a plain numeric scale should silently
        // fall back to the automatic algorithm.
        let s = continuous(0.0..=100.0)
            .with_temporal_interval(TemporalInterval::new(1, CalendarUnit::Week));
        let bs = s.breaks(5);
        assert!(!bs.is_empty(), "fallback should still produce breaks");
        // All breaks should be Value::Number (continuous output).
        assert!(bs.iter().all(|v| matches!(v, Value::Number(_))));
    }

    // ── Minor break overrides ──

    #[test]
    fn explicit_minor_breaks_pin_positions() {
        let s = continuous(0.0..=10.0).with_minor_breaks(vec![
            Value::Number(2.5),
            Value::Number(5.0),
            Value::Number(7.5),
        ]);
        let ms: Vec<f64> = s
            .minor_breaks(5)
            .iter()
            .filter_map(|v| v.as_number())
            .collect();
        assert_eq!(ms, vec![2.5, 5.0, 7.5]);
    }

    #[test]
    fn empty_minor_breaks_suppress_minors() {
        let s = continuous(0.0..=10.0).with_minor_breaks(Vec::new());
        assert!(s.minor_breaks(5).is_empty());
    }

    #[test]
    fn explicit_minor_breaks_apply_to_discrete_scales() {
        // The automatic algorithm has nothing to offer a discrete
        // domain, but a pinned list still positions gridlines.
        let s = discrete(["a", "b", "c"].into_iter().map(Into::into))
            .with_minor_breaks(vec![Value::Number(0.5)]);
        let ms: Vec<f64> = s
            .minor_breaks(0)
            .iter()
            .filter_map(|v| v.as_number())
            .collect();
        assert_eq!(ms, vec![0.5]);
    }

    #[test]
    fn minor_count_subdivides_each_major_interval() {
        let s = continuous(0.0..=10.0)
            .with_breaks(vec![
                Value::Number(0.0),
                Value::Number(5.0),
                Value::Number(10.0),
            ])
            .with_minor_count(4);
        let ms: Vec<f64> = s
            .minor_breaks(5)
            .iter()
            .filter_map(|v| v.as_number())
            .collect();
        assert_eq!(ms, vec![1.0, 2.0, 3.0, 4.0, 6.0, 7.0, 8.0, 9.0]);
    }

    #[test]
    fn minor_count_zero_suppresses_minors() {
        let s = continuous(0.0..=10.0).with_minor_count(0);
        assert!(s.minor_breaks(5).is_empty());
    }

    #[test]
    fn minor_count_overrides_the_transform_default() {
        // Log10 minors are normally the geometric 2..9 per decade.
        let s = continuous(1.0..=100.0)
            .with_transform(TransformKind::Log10)
            .with_minor_count(1);
        let majors: Vec<f64> = s.breaks(5).iter().filter_map(|v| v.as_number()).collect();
        let ms: Vec<f64> = s
            .minor_breaks(5)
            .iter()
            .filter_map(|v| v.as_number())
            .collect();
        assert_eq!(ms.len(), majors.len().saturating_sub(1));
    }

    #[test]
    fn minor_interval_skips_positions_carrying_a_major() {
        let s = continuous(0.0..=10.0)
            .with_interval(2.0)
            .with_minor_interval(0.5);
        let ms: Vec<f64> = s
            .minor_breaks(5)
            .iter()
            .filter_map(|v| v.as_number())
            .collect();
        assert!(
            ms.iter().all(|m| (m / 2.0).fract() != 0.0),
            "minor landed on a major: {ms:?}"
        );
        assert_eq!(ms.first(), Some(&0.5));
        assert_eq!(ms.len(), 15, "21 half-steps minus 6 majors: {ms:?}");
    }

    #[test]
    fn minor_interval_falls_back_on_discrete() {
        let s = discrete(["a", "b", "c"].into_iter().map(Into::into)).with_minor_interval(0.5);
        assert!(s.minor_breaks(0).is_empty());
    }

    #[test]
    fn minor_temporal_interval_emits_calendar_aligned_dates() {
        let s = temporal(Date::from_ymd(2024, 1, 1)..=Date::from_ymd(2024, 6, 30))
            .with_temporal_interval(TemporalInterval::new(1, CalendarUnit::Month))
            .with_minor_temporal_interval(TemporalInterval::new(1, CalendarUnit::Week));
        let minors = s.minor_breaks(5);
        assert!(!minors.is_empty(), "expected weekly minors in the span");
        assert!(
            minors.iter().all(|v| matches!(v, Value::Date(_))),
            "minors should carry the scale's calendar variant: {minors:?}"
        );
        // Month starts are majors; the weekly minors must skip them.
        let majors: Vec<f64> = s.breaks(5).iter().filter_map(|v| v.as_number()).collect();
        for m in minors.iter().filter_map(|v| v.as_number()) {
            assert!(!majors.contains(&m), "minor {m} coincides with a major");
        }
    }

    #[test]
    fn minor_temporal_interval_falls_back_on_numeric_scale() {
        let s = continuous(0.0..=100.0)
            .with_minor_temporal_interval(TemporalInterval::new(1, CalendarUnit::Week));
        let ms = s.minor_breaks(5);
        assert!(!ms.is_empty(), "fallback should still produce minors");
        assert!(ms.iter().all(|v| matches!(v, Value::Number(_))));
    }

    #[test]
    fn minor_numeric_interval_wraps_temporal_variants() {
        let s = temporal(Date::from_ymd(2024, 1, 1)..=Date::from_ymd(2024, 1, 31))
            .with_minor_interval(2.0);
        let ms = s.minor_breaks(5);
        assert!(!ms.is_empty());
        assert!(ms.iter().all(|v| matches!(v, Value::Date(_))), "{ms:?}");
    }

    #[test]
    fn clear_minor_breaks_reverts_to_auto() {
        let mut s = continuous(0.0..=10.0).with_minor_breaks(Vec::new());
        assert!(s.minor_breaks(5).is_empty());
        s.clear_minor_breaks();
        assert!(
            !s.minor_breaks(5).is_empty(),
            "expected automatic minors after clear"
        );
    }

    #[test]
    fn auto_minors_subdivide_a_pinned_major_interval() {
        // Quarterly majors → monthly minors, one per month that isn't
        // itself a quarter start. Without the pinned interval the auto
        // algorithm sizes minors from the tick target instead.
        let s = temporal(Date::from_ymd(2024, 1, 1)..=Date::from_ymd(2024, 12, 31))
            .with_temporal_interval(TemporalInterval::new(3, CalendarUnit::Month));
        let months: Vec<u8> = s
            .minor_breaks(5)
            .iter()
            .filter_map(|v| match v {
                Value::Date(d) => Some(Date::from_days(*d).to_ymd().1),
                _ => None,
            })
            .collect();
        assert_eq!(months, vec![2, 3, 5, 6, 8, 9, 11, 12]);
    }

    #[test]
    fn explicit_minors_win_over_a_pinned_major_interval() {
        let mid = Date::from_ymd(2024, 6, 15);
        let s = temporal(Date::from_ymd(2024, 1, 1)..=Date::from_ymd(2024, 12, 31))
            .with_temporal_interval(TemporalInterval::new(3, CalendarUnit::Month))
            .with_minor_breaks(vec![Value::Date(mid.to_days())]);
        let ms = s.minor_breaks(5);
        assert_eq!(ms.len(), 1);
        assert!(ms[0].key_eq(&Value::Date(mid.to_days())), "{ms:?}");
    }

    #[test]
    fn minor_override_leaves_majors_untouched() {
        let s = continuous(0.0..=10.0).with_minor_count(3);
        let auto = continuous(0.0..=10.0);
        let a: Vec<f64> = s.breaks(5).iter().filter_map(|v| v.as_number()).collect();
        let b: Vec<f64> = auto
            .breaks(5)
            .iter()
            .filter_map(|v| v.as_number())
            .collect();
        assert_eq!(a, b);
    }

    // ── Introspection ──

    #[test]
    fn breaks_spec_accessor_reflects_state() {
        let s = continuous(0.0..=10.0);
        assert!(s.breaks_spec().is_none());
        let s = s.with_interval(2.5);
        assert!(matches!(
            s.breaks_spec(),
            Some(BreaksSpec::NumericInterval(2.5))
        ));
    }

    #[test]
    fn minor_breaks_spec_accessor_reflects_state() {
        let s = continuous(0.0..=10.0);
        assert!(s.minor_breaks_spec().is_none());
        let s = s.with_minor_count(3);
        assert!(matches!(
            s.minor_breaks_spec(),
            Some(MinorBreaksSpec::CountBetween(3))
        ));
    }

    // ── Generation counter ──

    #[test]
    fn override_mutators_bump_generation() {
        let mut s = continuous(0.0..=10.0);
        let g0 = s.generation();
        s.set_breaks(vec![Value::Number(5.0)]);
        assert!(s.generation() > g0);
        let g1 = s.generation();
        s.set_labels(LabelSpec::new());
        assert!(s.generation() > g1);
        let g2 = s.generation();
        s.set_interval(1.0);
        assert!(s.generation() > g2);
        let g3 = s.generation();
        s.clear_breaks();
        assert!(s.generation() > g3);
    }

    #[test]
    fn minor_override_mutators_bump_generation() {
        let mut s = continuous(0.0..=10.0);
        let g0 = s.generation();
        s.set_minor_breaks(vec![Value::Number(5.0)]);
        assert!(s.generation() > g0);
        let g1 = s.generation();
        s.set_minor_count(2);
        assert!(s.generation() > g1);
        let g2 = s.generation();
        s.set_minor_interval(0.5);
        assert!(s.generation() > g2);
        let g3 = s.generation();
        s.set_minor_temporal_interval(TemporalInterval::new(1, CalendarUnit::Week));
        assert!(s.generation() > g3);
        let g4 = s.generation();
        s.clear_minor_breaks();
        assert!(s.generation() > g4);
    }

    #[test]
    fn override_chained_builders_do_not_bump_generation() {
        let s = continuous(0.0..=10.0)
            .with_breaks(vec![Value::Number(5.0)])
            .with_labels(LabelSpec::new())
            .with_interval(2.0);
        assert_eq!(s.generation(), 0);
    }
}
