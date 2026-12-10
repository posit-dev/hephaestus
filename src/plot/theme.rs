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
    export_theme, export_theme_diff, export_theme_part, load_theme, load_theme_file,
    load_theme_file_with_meta, load_theme_file_with_resolver, load_theme_part,
    load_theme_part_file, load_theme_part_file_with_meta, load_theme_part_file_with_resolver,
    load_theme_part_with_meta, load_theme_part_with_resolver, load_theme_with_meta,
    load_theme_with_resolver, LoadedTheme, ThemeRegistry, ThemeSource, ThemeYamlError,
    ThemeYamlMeta, API_VERSION,
};
