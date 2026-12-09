//! Cascade containers — wrap a single `Element<T>` with optional
//! per-channel and per-(channel, side) overrides.
//!
//! These are used for chrome categories where the whole element
//! overrides as a unit — grid lines (per-channel) and strips
//! (per-channel, per-side). The axis-specific cascade is richer
//! (per-AxisTheme-field) and lives in [`super::axis`].

use super::element::Element;

/// Container for a single element type that varies per projection
/// channel (no per-side distinction). Used for grid lines, which span
/// the panel and aren't anchored to a particular side.
#[derive(Debug, Clone, PartialEq)]
pub struct PerChannel<T> {
    /// Applies to both channels unless overridden by `by_channel[i]`.
    pub all: Element<T>,
    /// Per-channel override. `by_channel[0]` overrides `all` for
    /// channel 0; `by_channel[1]` for channel 1. Channel 0 / 1
    /// meaning is projection-defined (Cartesian = x / y; Polar =
    /// theta / radius).
    pub by_channel: [Element<T>; 2],
}

impl<T> PerChannel<T> {
    /// Construct with `all = Set(value)` and both channel overrides
    /// inheriting.
    pub fn new(value: T) -> Self {
        Self {
            all: Element::Set(value),
            by_channel: [Element::Inherit, Element::Inherit],
        }
    }

    /// Resolve for channel `ch`. Walks `by_channel[ch]` → `all`.
    /// Returns the first non-`Inherit` element. `Blank` short-circuits
    /// to `None`.
    pub fn resolve(&self, ch: u8) -> Option<&T> {
        let i = ch as usize;
        debug_assert!(i < 2, "channel index out of range: {ch}");
        let parent = self.all.as_set();
        self.by_channel.get(i).and_then(|e| e.cascade(parent))
    }
}

impl<T: Default> Default for PerChannel<T> {
    fn default() -> Self {
        Self {
            all: Element::Set(T::default()),
            by_channel: [Element::Inherit, Element::Inherit],
        }
    }
}

/// Container for a single element type that varies per
/// (projection channel, side). Used for strip backgrounds / strip
/// text — strips on different facet sides can be styled
/// independently.
///
/// Side 0 / 1 follows the same convention as the axis container:
/// - Cartesian: ch 0 side 0 = bottom, side 1 = top;
///   ch 1 side 0 = left,   side 1 = right.
/// - Polar:     ch 0 side 0 = outer perimeter, side 1 = inner;
///   ch 1 side 0 = primary spoke,   side 1 = secondary.
#[derive(Debug, Clone, PartialEq)]
pub struct Sided<T> {
    /// Applies to every (channel, side) unless overridden.
    pub all: Element<T>,
    /// Per-channel override. `by_channel[ch]` applies to both sides
    /// of channel `ch` unless `by_channel_side[ch][side]` overrides
    /// further.
    pub by_channel: [Element<T>; 2],
    /// Per-(channel, side) override. Most specific.
    pub by_channel_side: [[Element<T>; 2]; 2],
}

impl<T> Sided<T> {
    /// Construct with `all = Set(value)` and every override
    /// inheriting.
    pub fn new(value: T) -> Self {
        Self {
            all: Element::Set(value),
            by_channel: [Element::Inherit, Element::Inherit],
            by_channel_side: [
                [Element::Inherit, Element::Inherit],
                [Element::Inherit, Element::Inherit],
            ],
        }
    }

    /// Resolve for `(ch, side)`. Walks
    /// `by_channel_side[ch][side]` → `by_channel[ch]` → `all`,
    /// returning the first non-`Inherit` element. `Blank` short-
    /// circuits to `None`.
    pub fn resolve(&self, ch: u8, side: u8) -> Option<&T> {
        let ci = ch as usize;
        let si = side as usize;
        debug_assert!(ci < 2 && si < 2, "channel/side out of range: {ch}, {side}");
        let all = self.all.as_set();
        let by_ch = self.by_channel.get(ci).and_then(|e| e.cascade(all)).or(all);
        self.by_channel_side
            .get(ci)
            .and_then(|row| row.get(si))
            .and_then(|e| e.cascade(by_ch))
    }
}

/// Container for a sparse layer that alternates by position — `all`
/// applies everywhere, `odd` / `even` override it by parity. Used for
/// table body rows, where striping is a parity override on the shared
/// row theme rather than a separate element.
///
/// Unlike [`PerChannel`] and [`Sided`], which wrap `Element<T>` and
/// cascade wholesale, the layers here are sparse structs that cascade
/// per field, in the `AxisTheme` style — the container only orders the
/// layers; the layer type does the merging.
#[derive(Debug, Clone, PartialEq)]
pub struct Alternating<T> {
    /// Applies to every position.
    pub all: T,
    /// Overrides `all` on odd positions (1st, 3rd, …).
    pub odd: T,
    /// Overrides `all` on even positions (2nd, 4th, …).
    pub even: T,
}

impl<T: Default> Alternating<T> {
    /// Construct with `all` set and both parity layers empty.
    pub fn new(all: T) -> Self {
        Self {
            all,
            odd: T::default(),
            even: T::default(),
        }
    }
}

impl<T> Alternating<T> {
    /// The layers for a 0-based position, least specific first. The
    /// first position counts as odd.
    pub fn layers(&self, index: usize) -> [&T; 2] {
        if index % 2 == 0 {
            [&self.all, &self.odd]
        } else {
            [&self.all, &self.even]
        }
    }
}

impl<T: Default> Default for Alternating<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T: Default> Default for Sided<T> {
    fn default() -> Self {
        Self {
            all: Element::Set(T::default()),
            by_channel: [Element::Inherit, Element::Inherit],
            by_channel_side: [
                [Element::Inherit, Element::Inherit],
                [Element::Inherit, Element::Inherit],
            ],
        }
    }
}

// ─── Part-carrying containers ───────────────────────────────────────────────
//
// The same containers holding element *parts* rather than elements —
// the shape a `ThemePart` carries. Application merges slot by slot
// (`Inherit` keeps the base slot: a part container's layers always
// materialize, so `Inherit` must read as no-opinion), and composition
// layers one part container over another.

use super::element::{compose_slot, merge_slot_keep, ElementPartOf};

impl<P: ElementPartOf> PerChannel<P> {
    /// Merge this part container over `base`, slot by slot.
    pub fn apply_slots_to(&self, base: &mut PerChannel<P::Base>) {
        merge_slot_keep(&mut base.all, &self.all);
        for ch in 0..2 {
            merge_slot_keep(&mut base.by_channel[ch], &self.by_channel[ch]);
        }
    }

    /// The part container that means "`self` layered over `base`".
    pub fn merged_slots_over(&self, base: &Self) -> Self {
        Self {
            all: compose_slot(&self.all, &base.all),
            by_channel: [
                compose_slot(&self.by_channel[0], &base.by_channel[0]),
                compose_slot(&self.by_channel[1], &base.by_channel[1]),
            ],
        }
    }
}

impl<P: ElementPartOf> Sided<P> {
    /// Merge this part container over `base`, slot by slot.
    pub fn apply_slots_to(&self, base: &mut Sided<P::Base>) {
        merge_slot_keep(&mut base.all, &self.all);
        for ch in 0..2 {
            merge_slot_keep(&mut base.by_channel[ch], &self.by_channel[ch]);
            for side in 0..2 {
                merge_slot_keep(
                    &mut base.by_channel_side[ch][side],
                    &self.by_channel_side[ch][side],
                );
            }
        }
    }

    /// The part container that means "`self` layered over `base`".
    pub fn merged_slots_over(&self, base: &Self) -> Self {
        Self {
            all: compose_slot(&self.all, &base.all),
            by_channel: [
                compose_slot(&self.by_channel[0], &base.by_channel[0]),
                compose_slot(&self.by_channel[1], &base.by_channel[1]),
            ],
            by_channel_side: [
                [
                    compose_slot(&self.by_channel_side[0][0], &base.by_channel_side[0][0]),
                    compose_slot(&self.by_channel_side[0][1], &base.by_channel_side[0][1]),
                ],
                [
                    compose_slot(&self.by_channel_side[1][0], &base.by_channel_side[1][0]),
                    compose_slot(&self.by_channel_side[1][1], &base.by_channel_side[1][1]),
                ],
            ],
        }
    }
}
