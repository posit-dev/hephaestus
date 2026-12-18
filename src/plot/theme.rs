//! Theming system — configurable visuals for every chrome surface and
//! geom default in the plot layer.
//!
//! The theme tree lives in the `agalma` crate (sibling checkout
//! `../agalma`), which owns its design documentation; this module
//! re-exports the tree in full so `hephaestus::plot::theme` names
//! every item, and the `theme-yaml` feature forwards agalma's YAML
//! loader / exporter (format spec in agalma's `docs/theme-yaml.md`).
//! How the resolved theme reaches plots, geoms and chrome is
//! documented in `src/plot/AGENTS.md`.

pub use agalma::theme::*;

#[cfg(feature = "theme-yaml")]
pub use agalma::yaml;
#[cfg(feature = "theme-yaml")]
pub use agalma::yaml::{
    export_theme, export_theme_diff, export_theme_part, export_theme_part_diff, load_theme,
    load_theme_part, theme_schema_json, with_meta, LoadedTheme, ThemeKind, ThemeLoader,
    ThemeRegistry, ThemeSearchPath, ThemeSource, ThemeYamlError, ThemeYamlMeta, API_VERSION,
};

/// Translate a [`FontSpec`]'s pinned fields into [`crate::text::TextStyle`]
/// axes: family chain, weight, width ratio, style (italic / oblique
/// angle), OpenType feature toggles and variable-font axis assignments.
/// Fields left `None` leave the style untouched, so the caller seeds
/// its own fallbacks first and overrides what it must afterwards.
pub(crate) fn apply_font_spec(
    mut style: crate::text::TextStyle,
    spec: &FontSpec,
) -> crate::text::TextStyle {
    if let Some(family) = &spec.family {
        style = style.families(family.clone());
    }
    if let Some(weight) = spec.weight {
        style = style.weight(weight.0);
    }
    if let Some(width) = spec.width {
        style = style.width(font_width_ratio(width));
    }
    if let Some(font_style) = spec.style {
        style = style.style(font_style);
    }
    if !spec.features.is_empty() {
        style = style.features(spec.features.clone());
    }
    if !spec.variations.is_empty() {
        style = style.variations(spec.variations.clone());
    }
    style
}

/// The CSS `font-width` ratio a [`FontWidth`] keyword stands for.
pub(crate) fn font_width_ratio(width: FontWidth) -> f32 {
    match width {
        FontWidth::UltraCondensed => 0.5,
        FontWidth::ExtraCondensed => 0.625,
        FontWidth::Condensed => 0.75,
        FontWidth::SemiCondensed => 0.875,
        FontWidth::Normal => 1.0,
        FontWidth::SemiExpanded => 1.125,
        FontWidth::Expanded => 1.25,
        FontWidth::ExtraExpanded => 1.5,
        FontWidth::UltraExpanded => 2.0,
    }
}
