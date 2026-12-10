//! Theme-provided default sequences, materialized onto range-less
//! scales.
//!
//! A plot's scales are as authored: the registry a
//! [`PlotComposition`](crate::plot::PlotComposition) hands out never
//! carries theme state. At render time the theme's
//! [`ScaleDefaults`](crate::plot::theme::ScaleDefaults) are resolved
//! into concrete output ranges — palette-relative colours against the
//! theme's palette, anchored lengths against its
//! [`LengthAnchors`](crate::plot::theme::LengthAnchors) — and set on
//! the bound scales that lack a range, producing an *effective*
//! registry for the draw. The authored registry is never mutated, so a
//! theme swap or a retrained domain simply re-derives the effective
//! ranges on the next pass.
//!
//! Which default applies is decided by the bound channel
//! (`"fill"` / `"stroke"` / `"shape"` / …) and the scale type:
//! discrete scales take the theme's `discrete` sequence, every other
//! scale family the `continuous` one (zygos interpolates it across the
//! data range, bins included). A discrete sequence is indexed by
//! category — it must cover the trained domain. Anything the theme
//! cannot supply for a bound, range-less scale is a render-time error
//! ([`ScaleDefaultsError`]), since the alternative is rows silently
//! mapping to nothing.

use std::borrow::Cow;
use std::collections::HashMap;

use crate::plot::theme::{LengthAnchors, Theme};
use crate::scales::value::LinetypeStep;

use super::{InputRange, Scale, ScaleRegistry, ScaleTypeKind};

/// Why a theme's scale defaults cannot supply a range-less scale.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ScaleDefaultsError {
    /// A bound scale has no output range, and the theme carries no
    /// default sequence for the channel's kind on the scale's side
    /// (discrete / continuous).
    #[error(
        "scale `{scale}` (channel `{channel}`) has no output range, \
         and the theme provides no default {kind} sequence for {side} scales"
    )]
    MissingDefault {
        /// The geom channel the scale is bound to.
        channel: String,
        /// The registry name of the scale.
        scale: String,
        /// The channel kind (`"color"`, `"shape"`, …).
        kind: &'static str,
        /// `"discrete"` or `"continuous"`.
        side: &'static str,
    },

    /// A discrete theme sequence is indexed by category and ran out:
    /// the trained domain has more entries than the sequence.
    #[error(
        "scale `{scale}` (channel `{channel}`) has {need} categories, \
         but the theme's default {kind} sequence holds only {have} entries"
    )]
    ShortSequence {
        /// The geom channel the scale is bound to.
        channel: String,
        /// The registry name of the scale.
        scale: String,
        /// The channel kind (`"color"`, `"shape"`, …).
        kind: &'static str,
        /// Trained domain length.
        need: usize,
        /// Theme sequence length.
        have: usize,
    },

    /// The theme offers a continuous sequence for a kind whose values
    /// cannot be interpolated (shape names, linetype patterns).
    #[error(
        "scale `{scale}` (channel `{channel}`) is continuous, \
         but continuous default {kind} sequences are not supported"
    )]
    UnsupportedContinuous {
        /// The geom channel the scale is bound to.
        channel: String,
        /// The registry name of the scale.
        scale: String,
        /// The channel kind (`"shape"` or `"linetype"`).
        kind: &'static str,
    },

    /// One scale is bound to channels of different kinds and lacks an
    /// output range, so which default sequence applies is ambiguous.
    #[error(
        "scale `{scale}` is bound to both `{first}` and `{second}`; \
         with no output range the theme default to apply is ambiguous"
    )]
    ConflictingChannels {
        /// The registry name of the scale.
        scale: String,
        /// The first channel bound to the scale.
        first: String,
        /// The conflicting channel bound to the same scale.
        second: String,
    },
}

impl ScaleDefaultsError {
    /// The channel whose binding the error is reported against — the
    /// conflicting second channel for
    /// [`ScaleDefaultsError::ConflictingChannels`].
    pub fn channel(&self) -> &str {
        match self {
            Self::MissingDefault { channel, .. }
            | Self::ShortSequence { channel, .. }
            | Self::UnsupportedContinuous { channel, .. } => channel,
            Self::ConflictingChannels { second, .. } => second,
        }
    }

    /// The registry name of the scale the error is about.
    pub fn scale(&self) -> &str {
        match self {
            Self::MissingDefault { scale, .. }
            | Self::ShortSequence { scale, .. }
            | Self::UnsupportedContinuous { scale, .. }
            | Self::ConflictingChannels { scale, .. } => scale,
        }
    }
}

/// The visual channel kinds a theme can supply defaults for. Position
/// channels and geom-specific sub-channels are not represented — a
/// scale bound only to those never participates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChannelKind {
    /// `"fill"` / `"stroke"` / `"color"` — colour sequences.
    Color,
    /// `"shape"` — shape-registry name sequences.
    Shape,
    /// `"linetype"` — dash-pattern sequences.
    Linetype,
    /// `"alpha"` — opacity sequences.
    Alpha,
    /// `"size"` — point-diameter sequences, in pt.
    Size,
    /// `"linewidth"` — stroke-width sequences, in pt.
    Linewidth,
}

impl ChannelKind {
    /// The kind a channel name maps to, if it is a defaultable visual
    /// channel.
    fn of(channel: &str) -> Option<Self> {
        Some(match channel {
            "fill" | "stroke" | "color" => Self::Color,
            "shape" => Self::Shape,
            "linetype" => Self::Linetype,
            "alpha" => Self::Alpha,
            "size" => Self::Size,
            "linewidth" => Self::Linewidth,
            _ => return None,
        })
    }

    /// The kind's name, for error messages.
    fn name(self) -> &'static str {
        match self {
            Self::Color => "color",
            Self::Shape => "shape",
            Self::Linetype => "linetype",
            Self::Alpha => "alpha",
            Self::Size => "size",
            Self::Linewidth => "linewidth",
        }
    }
}

/// Which side of a theme's per-kind defaults a scale type draws from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    /// Indexed by category.
    Discrete,
    /// Interpolated (or indexed) across the data range by zygos.
    Continuous,
}

impl Side {
    /// The side a scale type takes: discrete scales index, everything
    /// else — ordinal, binned, temporal included — interpolates.
    fn of(kind: ScaleTypeKind) -> Option<Self> {
        Some(match kind {
            ScaleTypeKind::Discrete => Self::Discrete,
            ScaleTypeKind::Ordinal
            | ScaleTypeKind::Continuous
            | ScaleTypeKind::Temporal(_)
            | ScaleTypeKind::Binned => Self::Continuous,
            // Identity passes values through; a range is meaningless.
            ScaleTypeKind::Identity => return None,
        })
    }

    /// The side's name, for error messages.
    fn name(self) -> &'static str {
        match self {
            Self::Discrete => "discrete",
            Self::Continuous => "continuous",
        }
    }
}

/// The registry with the theme's default sequences materialized onto
/// every bound scale that lacks an output range.
///
/// `bindings` is `(channel, scale_name)` pairs, as a plot's
/// [`Plot::bindings`](crate::plot::Plot::bindings) iterator yields
/// them; a composition-level call passes the union across plots, so
/// the same channel may name several scales. Only scales bound to a
/// defaultable visual channel are considered, so position scales and
/// unbound scales pass through untouched, as does any scale that
/// already carries a range. Returns [`Cow::Borrowed`] when no scale
/// needed a default — the common no-theme-defaults case costs nothing.
///
/// Errors when a bound, range-less scale cannot be served: the theme
/// has no sequence for the channel's kind on the scale's side, a
/// discrete sequence is shorter than the trained domain, or the kind
/// cannot interpolate (continuous shape / linetype sequences).
pub fn effective_scales<'a, 'b>(
    registry: &'a ScaleRegistry,
    bindings: impl IntoIterator<Item = (&'b str, &'b str)>,
    theme: &Theme,
) -> Result<Cow<'a, ScaleRegistry>, ScaleDefaultsError> {
    // Scale name → (kind, channel). A scale bound to two channels of
    // the same kind (fill + stroke into one colour scale) is fine; of
    // different kinds, the default to apply is ambiguous.
    let mut wanted: HashMap<&str, (ChannelKind, &str)> = HashMap::new();
    for (channel, scale_name) in bindings {
        let Some(kind) = ChannelKind::of(channel) else {
            continue;
        };
        if let Some((prev_kind, prev_channel)) = wanted.get(scale_name) {
            if *prev_kind != kind {
                return Err(ScaleDefaultsError::ConflictingChannels {
                    scale: scale_name.to_string(),
                    first: (*prev_channel).to_string(),
                    second: channel.to_string(),
                });
            }
        } else {
            wanted.insert(scale_name, (kind, channel));
        }
    }
    if wanted.is_empty() {
        return Ok(Cow::Borrowed(registry));
    }

    let anchors = LengthAnchors::from_theme(theme);
    let mut effective: Option<ScaleRegistry> = None;
    for (scale_name, (kind, channel)) in wanted {
        let Some(scale) = registry.get(scale_name) else {
            continue;
        };
        if scale.output_range().is_some() {
            continue;
        }
        let Some(side) = Side::of(scale.scale_type_kind()) else {
            continue;
        };
        let mut resolved = scale.clone();
        apply_default(
            &mut resolved,
            kind,
            side,
            scale_name,
            channel,
            theme,
            anchors,
        )?;
        effective
            .get_or_insert_with(|| registry.clone())
            .insert(scale_name, resolved);
    }
    Ok(match effective {
        Some(reg) => Cow::Owned(reg),
        None => Cow::Borrowed(registry),
    })
}

/// Materialize the theme's default sequence for (`kind`, `side`) onto
/// `scale`, resolving palette-relative colours and anchored lengths as
/// the entries demand.
fn apply_default(
    scale: &mut Scale,
    kind: ChannelKind,
    side: Side,
    scale_name: &str,
    channel: &str,
    theme: &Theme,
    anchors: LengthAnchors,
) -> Result<(), ScaleDefaultsError> {
    match kind {
        ChannelKind::Color => {
            let seq = match side {
                Side::Discrete => &theme.scales.color.discrete,
                Side::Continuous => &theme.scales.color.continuous,
            };
            let seq = require(seq, kind, side, scale_name, channel)?;
            check_discrete_coverage(scale, seq.len(), kind, scale_name, channel)?;
            let colors = seq.iter().map(|c| c.resolve(&theme.palette)).collect();
            scale.set_range_colors(colors);
        }
        ChannelKind::Shape => {
            let seq = match side {
                Side::Discrete => &theme.scales.shape.discrete,
                Side::Continuous => {
                    if theme.scales.shape.continuous.is_some() {
                        return Err(ScaleDefaultsError::UnsupportedContinuous {
                            channel: channel.to_string(),
                            scale: scale_name.to_string(),
                            kind: kind.name(),
                        });
                    }
                    &None
                }
            };
            let seq = require(seq, kind, side, scale_name, channel)?;
            check_discrete_coverage(scale, seq.len(), kind, scale_name, channel)?;
            scale.set_range_strings(seq.clone());
        }
        ChannelKind::Linetype => {
            let seq: &Option<Vec<std::sync::Arc<[LinetypeStep]>>> = match side {
                Side::Discrete => &theme.scales.linetype.discrete,
                Side::Continuous => {
                    if theme.scales.linetype.continuous.is_some() {
                        return Err(ScaleDefaultsError::UnsupportedContinuous {
                            channel: channel.to_string(),
                            scale: scale_name.to_string(),
                            kind: kind.name(),
                        });
                    }
                    &None
                }
            };
            let seq = require(seq, kind, side, scale_name, channel)?;
            check_discrete_coverage(scale, seq.len(), kind, scale_name, channel)?;
            scale.set_range_linetypes(seq.clone());
        }
        ChannelKind::Alpha => {
            let seq = match side {
                Side::Discrete => &theme.scales.alpha.discrete,
                Side::Continuous => &theme.scales.alpha.continuous,
            };
            let seq = require(seq, kind, side, scale_name, channel)?;
            check_discrete_coverage(scale, seq.len(), kind, scale_name, channel)?;
            scale.set_range_numbers(seq.iter().map(|a| *a as f64).collect());
        }
        ChannelKind::Size => {
            let seq = match side {
                Side::Discrete => &theme.scales.size.discrete,
                Side::Continuous => &theme.scales.size.continuous,
            };
            let seq = require(seq, kind, side, scale_name, channel)?;
            check_discrete_coverage(scale, seq.len(), kind, scale_name, channel)?;
            // A relative entry reads as a fraction of the root text
            // size — the only parent a root-level size ramp has.
            scale.set_range_numbers(
                seq.iter()
                    .map(|l| l.resolve(anchors.text_size_pt, anchors))
                    .collect(),
            );
        }
        ChannelKind::Linewidth => {
            let seq = match side {
                Side::Discrete => &theme.scales.linewidth.discrete,
                Side::Continuous => &theme.scales.linewidth.continuous,
            };
            let seq = require(seq, kind, side, scale_name, channel)?;
            check_discrete_coverage(scale, seq.len(), kind, scale_name, channel)?;
            // Likewise, anchored to the theme's base linewidth.
            scale.set_range_numbers(
                seq.iter()
                    .map(|l| l.resolve(anchors.line_width_pt, anchors))
                    .collect(),
            );
        }
    }
    Ok(())
}

/// Unwrap a theme sequence, treating an empty one as no default: a
/// range of zero entries maps every row to nothing, which is the very
/// failure this pass exists to report.
fn require<'a, T>(
    seq: &'a Option<Vec<T>>,
    kind: ChannelKind,
    side: Side,
    scale_name: &str,
    channel: &str,
) -> Result<&'a Vec<T>, ScaleDefaultsError> {
    match seq {
        Some(seq) if !seq.is_empty() => Ok(seq),
        _ => Err(ScaleDefaultsError::MissingDefault {
            channel: channel.to_string(),
            scale: scale_name.to_string(),
            kind: kind.name(),
            side: side.name(),
        }),
    }
}

/// A discrete theme sequence is indexed by category: it must cover the
/// trained domain. An untrained scale has no domain to check against —
/// its rows map to nothing either way, which the draw path reports.
fn check_discrete_coverage(
    scale: &Scale,
    seq_len: usize,
    kind: ChannelKind,
    scale_name: &str,
    channel: &str,
) -> Result<(), ScaleDefaultsError> {
    if scale.scale_type_kind() != ScaleTypeKind::Discrete {
        return Ok(());
    }
    if let Some(InputRange::Discrete(domain)) = scale.input_range() {
        if domain.len() > seq_len {
            return Err(ScaleDefaultsError::ShortSequence {
                channel: channel.to_string(),
                scale: scale_name.to_string(),
                kind: kind.name(),
                need: domain.len(),
                have: seq_len,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::rgb;
    use crate::plot::scale;
    use crate::plot::scale::OutputRange;
    use crate::plot::theme::{Length, LengthAnchor, ThemeColor};
    use crate::scales::value::Value;

    /// Bindings for `(channel, scale_name)` pairs.
    fn bindings<'a>(pairs: &'a [(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
        pairs.to_vec()
    }

    /// A theme with a discrete and a continuous colour sequence:
    /// palette-relative entries, so resolution proves the palette is
    /// consulted.
    fn color_theme() -> Theme {
        let mut theme = Theme::default();
        theme.scales.color.discrete = Some(vec![
            ThemeColor::Accent,
            ThemeColor::Fixed(rgb(1.0, 0.0, 0.0)),
        ]);
        theme.scales.color.continuous = Some(vec![ThemeColor::Paper, ThemeColor::Ink]);
        theme
    }

    #[test]
    fn no_defaultable_bindings_borrows_the_registry() {
        let registry = ScaleRegistry::new().with("x", scale::continuous(0.0..=1.0));
        let theme = color_theme();
        let b = bindings(&[("x", "x")]);
        let eff = effective_scales(&registry, b, &theme).unwrap();
        assert!(matches!(eff, Cow::Borrowed(_)));
    }

    #[test]
    fn a_scale_with_a_range_is_left_alone() {
        let registry = ScaleRegistry::new().with(
            "s",
            scale::discrete([Value::from("a")]).range_colors([rgb(0.0, 1.0, 0.0)]),
        );
        let theme = color_theme();
        let b = bindings(&[("fill", "s")]);
        let eff = effective_scales(&registry, b, &theme).unwrap();
        assert!(matches!(eff, Cow::Borrowed(_)));
    }

    #[test]
    fn a_discrete_color_default_resolves_against_the_palette() {
        let registry =
            ScaleRegistry::new().with("s", scale::discrete([Value::from("a"), Value::from("b")]));
        let theme = color_theme();
        let b = bindings(&[("fill", "s")]);
        let eff = effective_scales(&registry, b, &theme).unwrap();
        let Cow::Owned(reg) = eff else {
            panic!("expected an owned registry");
        };
        let scale = reg.get("s").unwrap();
        assert_eq!(
            scale.output_range(),
            Some(&OutputRange::Colors(vec![
                theme.palette.accent,
                rgb(1.0, 0.0, 0.0)
            ]))
        );
        // The authored registry is untouched.
        assert!(registry.get("s").unwrap().output_range().is_none());
    }

    #[test]
    fn a_continuous_color_default_applies_to_a_binned_scale() {
        let registry =
            ScaleRegistry::new().with("s", scale::binned(0.0..=10.0, vec![0.0, 5.0, 10.0]));
        let theme = color_theme();
        let b = bindings(&[("fill", "s")]);
        let eff = effective_scales(&registry, b, &theme).unwrap();
        let Cow::Owned(reg) = eff else {
            panic!("expected an owned registry");
        };
        assert_eq!(
            reg.get("s").unwrap().output_range(),
            Some(&OutputRange::Colors(vec![
                theme.palette.paper,
                theme.palette.ink
            ]))
        );
    }

    #[test]
    fn a_missing_default_is_an_error() {
        let registry = ScaleRegistry::new().with("s", scale::discrete([Value::from("a")]));
        let theme = Theme::default();
        let b = bindings(&[("fill", "s")]);
        let err = effective_scales(&registry, b, &theme).unwrap_err();
        assert!(matches!(err, ScaleDefaultsError::MissingDefault { .. }));
    }

    #[test]
    fn a_short_discrete_sequence_is_an_error() {
        let registry = ScaleRegistry::new().with(
            "s",
            scale::discrete([Value::from("a"), Value::from("b"), Value::from("c")]),
        );
        let theme = color_theme(); // two discrete colours, three categories
        let b = bindings(&[("fill", "s")]);
        let err = effective_scales(&registry, b, &theme).unwrap_err();
        assert!(matches!(
            err,
            ScaleDefaultsError::ShortSequence {
                need: 3,
                have: 2,
                ..
            }
        ));
    }

    #[test]
    fn a_continuous_shape_default_is_an_error() {
        let registry = ScaleRegistry::new().with("s", scale::continuous(0.0..=1.0));
        let mut theme = Theme::default();
        theme.scales.shape.continuous = Some(vec!["circle".into(), "square".into()]);
        let b = bindings(&[("shape", "s")]);
        let err = effective_scales(&registry, b, &theme).unwrap_err();
        assert!(matches!(
            err,
            ScaleDefaultsError::UnsupportedContinuous { .. }
        ));
    }

    #[test]
    fn a_size_default_resolves_anchored_lengths() {
        let registry = ScaleRegistry::new().with("s", scale::discrete([Value::from("a")]));
        let mut theme = Theme::default();
        theme.scales.size.discrete = Some(vec![Length::Anchored(LengthAnchor::TextSize, 0.5)]);
        let b = bindings(&[("size", "s")]);
        let eff = effective_scales(&registry, b, &theme).unwrap();
        let Cow::Owned(reg) = eff else {
            panic!("expected an owned registry");
        };
        let want = LengthAnchors::from_theme(&theme).text_size_pt * 0.5;
        assert_eq!(
            reg.get("s").unwrap().output_range(),
            Some(&OutputRange::Numbers(vec![want]))
        );
    }

    #[test]
    fn fill_and_stroke_may_share_one_color_scale() {
        let registry = ScaleRegistry::new().with("s", scale::discrete([Value::from("a")]));
        let theme = color_theme();
        let b = bindings(&[("fill", "s"), ("stroke", "s")]);
        assert!(effective_scales(&registry, b, &theme).is_ok());
    }

    #[test]
    fn one_scale_bound_to_different_kinds_is_an_error() {
        let registry = ScaleRegistry::new().with("s", scale::discrete([Value::from("a")]));
        let theme = color_theme();
        let b = bindings(&[("fill", "s"), ("shape", "s")]);
        let err = effective_scales(&registry, b, &theme).unwrap_err();
        assert!(matches!(
            err,
            ScaleDefaultsError::ConflictingChannels { .. }
        ));
    }

    #[test]
    fn an_unbound_scale_is_never_touched() {
        let registry = ScaleRegistry::new()
            .with("unbound", scale::discrete([Value::from("a")]))
            .with("s", scale::discrete([Value::from("a")]));
        let theme = color_theme();
        let b = bindings(&[("fill", "s")]);
        let eff = effective_scales(&registry, b, &theme).unwrap();
        let Cow::Owned(reg) = eff else {
            panic!("expected an owned registry");
        };
        assert!(reg.get("unbound").unwrap().output_range().is_none());
    }
}
