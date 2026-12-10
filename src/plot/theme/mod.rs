//! Theming system — configurable visuals for every chrome surface and
//! geom default in the plot layer.
//!
//! See `src/plot/theme/AGENTS.md` for the module's role and the design
//! choices behind it. Briefly:
//!
//! - The top-level [`Theme`] is carried by `PlotComposition` (as an
//!   `Arc<Theme>`) and applied to every attached `Plot`. Plots can
//!   carry an optional `ThemePart` override that's merged on top at
//!   render.
//! - Element colors are [`ThemeColor`] references into the theme's
//!   [`Palette`] (`paper` / `ink` / `accent`). Swap `paper` ↔ `ink`
//!   with `Theme::invert()` to flip a light theme into a dark theme.
//! - Numeric measurements are [`Length`] — either absolute pt or
//!   `Rel(n)` against the inherited parent (ggplot2's `rel()`).
//! - Three reusable element types — [`TextElement`], [`LineElement`],
//!   [`RectElement`]. Every chrome slot is an [`Element<T>`] =
//!   `Inherit | Blank | Set`.
//! - Axis-like chrome (plot axes + legends' tick component) shares
//!   one [`AxisTheme`] struct, with a three-layer cascade for plot
//!   axes ([`PerAxis`]).
//! - Legends factor into a [`LegendTheme`] with [`KeyTheme`] /
//!   [`BarTheme`] sub-structs for symmetry.

pub mod axis;
pub mod builtin;
pub mod cascade;
pub mod element;
pub mod font;
pub mod geom;
pub mod legend;
pub mod length;
pub mod palette;
pub mod plot;
pub mod table;
#[allow(clippy::module_inception)]
pub mod theme;
#[cfg(feature = "theme-yaml")]
pub(crate) mod walk;
#[cfg(feature = "theme-yaml")]
pub mod yaml;

#[cfg(test)]
mod tests;

pub use crate::scales::Locale;
pub use crate::text::rich::{RichTextSheetBase, RichTextSheetPart};
pub use axis::{
    axis_concrete_defaults, AxisTheme, PerAxis, ResolvedAxis, TitleLocation,
    DEFAULT_AXIS_TITLE_SIZE_PT, DEFAULT_MINOR_TICK_LENGTH_PT, DEFAULT_TICK_GAP_PT,
    DEFAULT_TICK_LENGTH_PT, DEFAULT_TITLE_GAP_PT,
};
pub use axis::{AxisThemePart, PerAxisPart};
pub use cascade::{Alternating, PerChannel, Sided};
pub use element::{
    line_concrete_defaults, rect_concrete_defaults, text_concrete_defaults, AlignTo, Element,
    HAlign, LineElement, LineStyle, RectElement, Rotation, Substrokes, TextElement, VAlign,
    DEFAULT_LINEWIDTH_PT, DEFAULT_TEXT_LINEHEIGHT, DEFAULT_TEXT_SIZE_PT,
};
pub use element::{
    LineElementClear, LineElementPart, RectElementClear, RectElementPart, TextElementClear,
    TextElementPart,
};
pub use font::{
    FontFamily, FontFeature, FontSpec, FontStyle, FontVariation, FontWeight, FontWidth,
};
pub use geom::{
    GeomTheme, ImageDefaults, LineDefaults, PointDefaults, ShapeDefaults, TextDefaults,
    TextFitDefaults, TextPathDefaults, DEFAULT_GEOM_ANCHOR, DEFAULT_GEOM_FONT_WEIGHT,
    DEFAULT_IMAGE_OPACITY, DEFAULT_MARKER_OUTLINE_PT, DEFAULT_MAX_FONT_PT, DEFAULT_MIN_FONT_PT,
    DEFAULT_POINT_SHAPE, DEFAULT_POINT_SIZE_PT, DEFAULT_TEXT_GEOM_SIZE_PT,
    DEFAULT_TEXT_PATH_ANCHOR_X,
};
pub use geom::{
    GeomThemePart, ImageDefaultsPart, LineDefaultsPart, PointDefaultsPart, ShapeDefaultsPart,
    TextDefaultsPart, TextFitDefaultsPart, TextPathDefaultsPart,
};
pub use legend::{
    BarTheme, Direction, KeyTheme, LegendTheme, DEFAULT_BAR_LENGTH, DEFAULT_BAR_WIDTH,
    DEFAULT_KEY_SIZE,
};
pub use legend::{BarThemePart, KeyThemePart, LegendThemePart};
pub use length::{pt, rel, Length, LengthAnchor, LengthAnchors, Margin, MarginPart};
pub use palette::{Palette, PalettePart, ThemeColor};
pub use plot::{PlotTheme, PlotThemePart, DEFAULT_LEGEND_GAP_PT, DEFAULT_LEGEND_SPACING_PT};
pub use table::{
    FrameSide, InteriorOrientation, RegionRules, RegionRulesPart, ResolvedRule, ResolvedTableCells,
    RulePosition, RuleRegion, TableCellTheme, TableCellThemePart, TableHeading, TableHeadingPart,
    TableRules, TableRulesPart, TableTheme, TableThemePart,
};
pub use theme::{SharedTheme, Theme, ThemePart};
#[cfg(feature = "theme-yaml")]
pub use yaml::{
    export_theme, export_theme_diff, export_theme_part, load_theme, load_theme_file,
    load_theme_file_with_meta, load_theme_file_with_resolver, load_theme_part,
    load_theme_part_file, load_theme_part_file_with_meta, load_theme_part_file_with_resolver,
    load_theme_part_with_meta, load_theme_part_with_resolver, load_theme_with_meta,
    load_theme_with_resolver, LoadedTheme, ThemeRegistry, ThemeSource, ThemeYamlError,
    ThemeYamlMeta, API_VERSION,
};
