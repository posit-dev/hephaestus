//! The pick vocabulary the plot layer speaks.
//!
//! [`crate::pick`] is chart-agnostic on purpose: a [`PickScope`] carries a
//! `&'static str` kind and two optional fields, and nothing down there knows
//! what an axis is. This module supplies the meanings — the constructors
//! plot code pushes, and the typed view a consumer reads a hit back through.
//! It is the same split [`Slot::name`] and the `Region` trait already use
//! between the composition anatomy and the layout solver.
//!
//! # The grammar
//!
//! ```text
//! composition → plot? → region(Slot) → [axis|legend|geom]? → part → item?
//! ```
//!
//! Only `region` and `part` are always present. The middle group frame
//! appears where there is a sub-object with its own identity — an axis, a
//! legend block, a geom. `plot` is absent for composition-level chrome,
//! because the figure title has no owning plot.

use std::sync::Arc;

use crate::composition::Slot;
use crate::pick::{PickPath, PickScope};
use crate::plot::chrome::axis::AxisId;
use crate::plot::plot::GeomId;

/// Scope kinds. Interned as `&'static str` in the scope itself; these are
/// the names the typed accessors match on.
pub mod kind {
    /// A whole composition, named by its composition id.
    pub const COMPOSITION: &str = "composition";
    /// One plot, named by patch id and numbered within that patch.
    pub const PLOT: &str = "plot";
    /// An anatomical region, named by [`Slot::name`](crate::composition::Slot::name).
    pub const REGION: &str = "region";
    /// One axis, named by its scale and numbered by its `AxisId`.
    pub const AXIS: &str = "axis";
    /// One legend block, named by its domain scale.
    pub const LEGEND: &str = "legend";
    /// One geom, numbered by its `GeomId`.
    pub const GEOM: &str = "geom";
    /// One table, named by its patch id.
    pub const TABLE: &str = "table";
    /// A distinguishable piece of chrome — see [`PlotPart`](super::PlotPart).
    pub const PART: &str = "part";
    /// An ordinal within a part: a break index, a legend row, a key.
    pub const ITEM: &str = "item";
}

/// A distinguishable piece of chrome inside an anatomical region.
///
/// Finer-grained than [`Slot`], deliberately: a slot is a layout concept and
/// owns a rect, while a part is a drawing concept with no rect of its own.
/// Keeping them separate is what stops [`Slot::placement`] — which is total
/// over the anatomy — from having to answer for tick marks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PlotPart {
    // Panel and background.
    Background,
    PanelBackground,
    GridMajor,
    GridMinor,
    Graticule,
    PanelOutline,
    // Axis.
    AxisLine,
    /// The whole rail band the axis draws in — line, ticks, labels and
    /// the gaps between them — so a point anywhere on the rail reports
    /// the axis rather than whatever shows through the gaps. Drawn
    /// transparent; the line, ticks and labels layer over it.
    AxisRail,
    AxisTick,
    AxisMinorTick,
    AxisTickLabel,
    AxisTitle,
    // Strip.
    StripBackground,
    StripLabel,
    // Legend.
    LegendBackground,
    LegendTitle,
    LegendKeyFrame,
    LegendKey,
    LegendLabel,
    /// The gradient ramp itself. A colorbar's tick rail is drawn by the same
    /// code as any axis and reports the `Axis*` parts; the enclosing
    /// `legend` frame is what says it belongs to a legend.
    ColorbarBar,
    // Free text.
    Title,
    Subtitle,
    Caption,
    // Table.
    TableTitle,
    TableSubtitle,
    TableCaption,
    TableSpanner,
    TableColumnLabel,
    TableStubHead,
    TableStub,
    TableCell,
    TableRowGroup,
    TableSummary,
    TableGrandSummary,
    TableFootnote,
    TableRule,
}

impl PlotPart {
    /// Stable snake_case identifier. Same contract as [`Slot::name`]: it is
    /// the wire form, so it may be matched on and must not drift.
    pub const fn name(self) -> &'static str {
        match self {
            PlotPart::Background => "background",
            PlotPart::PanelBackground => "panel_background",
            PlotPart::GridMajor => "grid_major",
            PlotPart::GridMinor => "grid_minor",
            PlotPart::Graticule => "graticule",
            PlotPart::PanelOutline => "panel_outline",
            PlotPart::AxisLine => "axis_line",
            PlotPart::AxisRail => "axis_rail",
            PlotPart::AxisTick => "axis_tick",
            PlotPart::AxisMinorTick => "axis_minor_tick",
            PlotPart::AxisTickLabel => "axis_tick_label",
            PlotPart::AxisTitle => "axis_title",
            PlotPart::StripBackground => "strip_background",
            PlotPart::StripLabel => "strip_label",
            PlotPart::LegendBackground => "legend_background",
            PlotPart::LegendTitle => "legend_title",
            PlotPart::LegendKeyFrame => "legend_key_frame",
            PlotPart::LegendKey => "legend_key",
            PlotPart::LegendLabel => "legend_label",
            PlotPart::ColorbarBar => "colorbar_bar",
            PlotPart::Title => "title",
            PlotPart::Subtitle => "subtitle",
            PlotPart::Caption => "caption",
            PlotPart::TableTitle => "table_title",
            PlotPart::TableSubtitle => "table_subtitle",
            PlotPart::TableCaption => "table_caption",
            PlotPart::TableSpanner => "table_spanner",
            PlotPart::TableColumnLabel => "table_column_label",
            PlotPart::TableStubHead => "table_stub_head",
            PlotPart::TableStub => "table_stub",
            PlotPart::TableCell => "table_cell",
            PlotPart::TableRowGroup => "table_row_group",
            PlotPart::TableSummary => "table_summary",
            PlotPart::TableGrandSummary => "table_grand_summary",
            PlotPart::TableFootnote => "table_footnote",
            PlotPart::TableRule => "table_rule",
        }
    }

    /// The part a [`Self::name`] identifier came from.
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "background" => PlotPart::Background,
            "panel_background" => PlotPart::PanelBackground,
            "grid_major" => PlotPart::GridMajor,
            "grid_minor" => PlotPart::GridMinor,
            "graticule" => PlotPart::Graticule,
            "panel_outline" => PlotPart::PanelOutline,
            "axis_line" => PlotPart::AxisLine,
            "axis_rail" => PlotPart::AxisRail,
            "axis_tick" => PlotPart::AxisTick,
            "axis_minor_tick" => PlotPart::AxisMinorTick,
            "axis_tick_label" => PlotPart::AxisTickLabel,
            "axis_title" => PlotPart::AxisTitle,
            "strip_background" => PlotPart::StripBackground,
            "strip_label" => PlotPart::StripLabel,
            "legend_background" => PlotPart::LegendBackground,
            "legend_title" => PlotPart::LegendTitle,
            "legend_key_frame" => PlotPart::LegendKeyFrame,
            "legend_key" => PlotPart::LegendKey,
            "legend_label" => PlotPart::LegendLabel,
            "colorbar_bar" => PlotPart::ColorbarBar,
            "title" => PlotPart::Title,
            "subtitle" => PlotPart::Subtitle,
            "caption" => PlotPart::Caption,
            "table_title" => PlotPart::TableTitle,
            "table_subtitle" => PlotPart::TableSubtitle,
            "table_caption" => PlotPart::TableCaption,
            "table_spanner" => PlotPart::TableSpanner,
            "table_column_label" => PlotPart::TableColumnLabel,
            "table_stub_head" => PlotPart::TableStubHead,
            "table_stub" => PlotPart::TableStub,
            "table_cell" => PlotPart::TableCell,
            "table_row_group" => PlotPart::TableRowGroup,
            "table_summary" => PlotPart::TableSummary,
            "table_grand_summary" => PlotPart::TableGrandSummary,
            "table_footnote" => PlotPart::TableFootnote,
            "table_rule" => PlotPart::TableRule,
            _ => return None,
        })
    }

    /// Every part, in declaration order.
    pub const ALL: [PlotPart; 35] = [
        PlotPart::Background,
        PlotPart::PanelBackground,
        PlotPart::GridMajor,
        PlotPart::GridMinor,
        PlotPart::Graticule,
        PlotPart::PanelOutline,
        PlotPart::AxisLine,
        PlotPart::AxisTick,
        PlotPart::AxisMinorTick,
        PlotPart::AxisTickLabel,
        PlotPart::AxisTitle,
        PlotPart::StripBackground,
        PlotPart::StripLabel,
        PlotPart::LegendBackground,
        PlotPart::LegendTitle,
        PlotPart::LegendKeyFrame,
        PlotPart::LegendKey,
        PlotPart::LegendLabel,
        PlotPart::ColorbarBar,
        PlotPart::Title,
        PlotPart::Subtitle,
        PlotPart::Caption,
        PlotPart::TableTitle,
        PlotPart::TableSubtitle,
        PlotPart::TableCaption,
        PlotPart::TableSpanner,
        PlotPart::TableColumnLabel,
        PlotPart::TableStubHead,
        PlotPart::TableStub,
        PlotPart::TableCell,
        PlotPart::TableRowGroup,
        PlotPart::TableSummary,
        PlotPart::TableGrandSummary,
        PlotPart::TableFootnote,
        PlotPart::TableRule,
    ];
}

// ─── Scope constructors ──────────────────────────────────────────────────
//
// The only way plot code builds a frame. Group vs Target lives here rather
// than at the call sites, so "chrome is a target, structure is not" cannot
// be got wrong one call site at a time.

/// A whole composition, named by its composition id.
pub fn composition_scope(id: &str) -> PickScope {
    PickScope::group(kind::COMPOSITION).with_name(id)
}

/// One plot, addressed the way
/// [`PlotComposition::update_plot_at`](crate::plot::PlotComposition::update_plot_at)
/// addresses it.
pub fn plot_scope(patch_id: &Arc<str>, index_in_patch: u32) -> PickScope {
    PickScope::group(kind::PLOT)
        .with_name(patch_id.clone())
        .with_index(index_in_patch)
}

/// An anatomical region. Its name is the layout lookup key, so a hit
/// round-trips into `CompositionLayout::get` to recover the region's rect.
pub fn region_scope(slot: Slot) -> PickScope {
    PickScope::group(kind::REGION).with_name(slot.name())
}

/// A region placed with `place_at` rather than into the fixed anatomy.
pub fn named_region_scope(name: &str) -> PickScope {
    PickScope::group(kind::REGION).with_name(name)
}

/// One table, named by its patch id. A table holds no plots, so its
/// scope replaces `plot` in the grammar: `composition → table →
/// region → part → item`, where the item index is the cell's 0-based
/// ordinal within its section (body row for body and stub cells,
/// summary row for summary cells), or the cell's grid column for a
/// column label or spanner; other heading and free-text cells carry
/// no item.
pub fn table_scope(patch_id: &str) -> PickScope {
    PickScope::group(kind::TABLE).with_name(patch_id)
}

/// One geom within a plot.
pub fn geom_scope(id: GeomId) -> PickScope {
    PickScope::group(kind::GEOM).with_index(id.raw())
}

/// One axis, carrying the scale that drives it so a consumer can re-derive a
/// break value from an [`PlotPath::item`] ordinal.
pub fn axis_scope(id: Option<AxisId>, scale_name: Option<&str>) -> PickScope {
    let mut s = PickScope::group(kind::AXIS);
    if let Some(name) = scale_name {
        s = s.with_name(name);
    }
    if let Some(id) = id {
        s = s.with_index(id.raw());
    }
    s
}

/// One legend block, numbered within its side's stack.
pub fn legend_scope(block: u32, domain_scale: &str) -> PickScope {
    PickScope::group(kind::LEGEND)
        .with_name(domain_scale)
        .with_index(block)
}

/// A piece of chrome. **A target**: whatever is drawn directly inside is
/// indexed even though chrome carries no [`PickId`](crate::pick::PickId).
pub fn part_scope(part: PlotPart) -> PickScope {
    PickScope::target(kind::PART).with_name(part.name())
}

/// A piece of chrome that repeats per channel — gridlines, mostly. The index
/// is the `PerChannel` coordinate, i.e. the theme's own addressing.
pub fn part_scope_for_channel(part: PlotPart, channel: u8) -> PickScope {
    PickScope::target(kind::PART)
        .with_name(part.name())
        .with_index(u32::from(channel))
}

/// An ordinal within a part: a break index, a legend row, a key.
pub fn item_scope(index: u32) -> PickScope {
    PickScope::target(kind::ITEM).with_index(index)
}

// ─── Typed view ──────────────────────────────────────────────────────────

/// A [`PickPath`] read through the plot layer's vocabulary.
///
/// Every accessor searches inward-out, so the innermost frame of a kind wins
/// — which is what you want when a legend sits inside a panel.
#[derive(Debug, Clone, Copy)]
pub struct PlotPath<'a>(PickPath<'a>);

impl<'a> PlotPath<'a> {
    /// Read a raw path through the plot vocabulary.
    pub fn new(path: PickPath<'a>) -> Self {
        Self(path)
    }

    /// The underlying untyped path.
    pub fn raw(&self) -> PickPath<'a> {
        self.0
    }

    /// Id of the composition the hit belongs to.
    pub fn composition(&self) -> Option<&'a str> {
        self.0.find(kind::COMPOSITION).and_then(|s| s.name())
    }

    /// `(patch_id, index_in_patch)` — the pair
    /// [`PlotComposition::update_plot_at`](crate::plot::PlotComposition::update_plot_at)
    /// takes. `None` for composition-level chrome, which has no owning plot.
    pub fn plot(&self) -> Option<(&'a str, u32)> {
        let s = self.0.find(kind::PLOT)?;
        Some((s.name()?, s.index().unwrap_or(0)))
    }

    /// The anatomical region, when the hit is in one. `None` for a
    /// `place_at` region — see [`Self::region_name`].
    pub fn region(&self) -> Option<Slot> {
        Slot::from_name(self.region_name()?)
    }

    /// The region's lookup name, anatomical or not.
    pub fn region_name(&self) -> Option<&'a str> {
        self.0.find(kind::REGION).and_then(|s| s.name())
    }

    /// The geom the hit came from, if it was a mark.
    pub fn geom(&self) -> Option<GeomId> {
        self.0
            .find(kind::GEOM)
            .and_then(|s| s.index())
            .map(GeomId::new)
    }

    /// The axis the hit belongs to, if it was axis chrome.
    pub fn axis(&self) -> Option<AxisId> {
        self.0
            .find(kind::AXIS)
            .and_then(|s| s.index())
            .map(AxisId::new)
    }

    /// Name of the scale driving the enclosing axis or legend.
    ///
    /// The key for recovering a domain value: with [`Self::item`] it gives
    /// `registry.get(scale).breaks(n)[item]`. Carrying the name rather than
    /// the value is deliberate — a
    /// [`Value`](crate::scales::value::Value) is not hashable, and a name
    /// resolves against the live scale rather than a snapshot of it.
    pub fn scale(&self) -> Option<&'a str> {
        self.0
            .find(kind::AXIS)
            .or_else(|| self.0.find(kind::LEGEND))
            .and_then(|s| s.name())
    }

    /// Which legend block, within its side's stack.
    pub fn legend_block(&self) -> Option<u32> {
        self.0.find(kind::LEGEND).and_then(|s| s.index())
    }

    /// The piece of chrome that was hit.
    pub fn part(&self) -> Option<PlotPart> {
        PlotPart::from_name(self.0.find(kind::PART)?.name()?)
    }

    /// The channel a per-channel part belongs to — gridlines carry the
    /// `PerChannel` index the theme stores them under.
    pub fn part_channel(&self) -> Option<u8> {
        self.0
            .find(kind::PART)
            .and_then(|s| s.index())
            .and_then(|i| u8::try_from(i).ok())
    }

    /// Ordinal within the part: break index, legend row, key index.
    pub fn item(&self) -> Option<u32> {
        self.0.find(kind::ITEM).and_then(|s| s.index())
    }

    /// The table the hit belongs to, named by its patch id.
    pub fn table(&self) -> Option<&'a str> {
        self.0.find(kind::TABLE).and_then(|s| s.name())
    }
}

/// The theme-tree path a hit maps to: the dotted address of the theme
/// slot that styles it.
///
/// Paths read `axis.text.x.bottom`, `panel.grid.major.y`,
/// `legend.axis.text`, `strip.background.y.left`, `plot.title`. Region
/// plus part already *is* a theme address (see [`theme_channel_side`]);
/// this renders it as a string. The intermediate nodes (`axis.text.x`,
/// `axis.text`, `text`) are theme nodes too, so a consumer wanting the
/// inheritance chain truncates rather than remaps.
///
/// Returns `None` for parts with no theme slot — graticules and geom
/// marks, which are styled by data mappings rather than chrome.
pub fn theme_path(path: &PlotPath<'_>) -> Option<String> {
    let part = path.part()?;
    let channel_side = path.region().and_then(theme_channel_side);
    let in_legend = path.legend_block().is_some();

    /// Channel index to its theme-path segment.
    fn channel_name(ch: u8) -> &'static str {
        match ch {
            0 => "x",
            _ => "y",
        }
    }

    /// `(channel, side)` to its theme-path segment.
    fn side_name(ch: u8, side: u8) -> &'static str {
        match (ch, side) {
            (0, 0) => "bottom",
            (0, _) => "top",
            (1, 0) => "left",
            _ => "right",
        }
    }

    /// Append channel and side qualifiers, when the hit carries them.
    fn qualified(base: &str, channel_side: Option<(u8, u8)>) -> String {
        match channel_side {
            Some((ch, side)) => {
                format!("{base}.{}.{}", channel_name(ch), side_name(ch, side))
            }
            None => base.to_string(),
        }
    }

    Some(match part {
        PlotPart::Title => "plot.title".to_string(),
        PlotPart::Subtitle => "plot.subtitle".to_string(),
        PlotPart::Caption => "plot.caption".to_string(),
        PlotPart::Background => "plot.background".to_string(),
        PlotPart::PanelBackground => "panel.background".to_string(),
        PlotPart::PanelOutline => "panel.border".to_string(),
        PlotPart::GridMajor | PlotPart::GridMinor => {
            let base = if part == PlotPart::GridMajor {
                "panel.grid.major"
            } else {
                "panel.grid.minor"
            };
            match path.part_channel() {
                Some(ch) => format!("{base}.{}", channel_name(ch)),
                None => base.to_string(),
            }
        }
        PlotPart::AxisLine
        | PlotPart::AxisTick
        | PlotPart::AxisMinorTick
        | PlotPart::AxisTickLabel
        | PlotPart::AxisTitle => {
            let slot = match part {
                PlotPart::AxisLine => "line",
                PlotPart::AxisTick => "ticks",
                PlotPart::AxisMinorTick => "ticks_minor",
                PlotPart::AxisTickLabel => "text",
                _ => "title",
            };
            if in_legend {
                // Legends reuse `AxisTheme` for their tick component;
                // `axis.title` is ignored there, so an axis title hit
                // inside a legend is the legend's own title.
                match part {
                    PlotPart::AxisTitle => "legend.title".to_string(),
                    _ => format!("legend.axis.{slot}"),
                }
            } else {
                qualified(&format!("axis.{slot}"), channel_side)
            }
        }
        PlotPart::StripBackground => qualified("strip.background", channel_side),
        PlotPart::StripLabel => qualified("strip.text", channel_side),
        PlotPart::LegendBackground => "legend.background".to_string(),
        PlotPart::LegendTitle => "legend.title".to_string(),
        PlotPart::LegendKeyFrame => "legend.key.frame".to_string(),
        PlotPart::LegendKey => "legend.key".to_string(),
        PlotPart::LegendLabel => "legend.axis.text".to_string(),
        PlotPart::ColorbarBar => "legend.bar".to_string(),
        // Table chrome — the table sub-theme addresses these.
        PlotPart::TableTitle => "table.title".to_string(),
        PlotPart::TableSubtitle => "table.subtitle".to_string(),
        PlotPart::TableCaption => "table.caption".to_string(),
        PlotPart::TableSpanner | PlotPart::TableColumnLabel => "table.heading".to_string(),
        PlotPart::TableStubHead | PlotPart::TableStub => "table.stub".to_string(),
        PlotPart::TableCell => "table.cell".to_string(),
        PlotPart::TableRowGroup | PlotPart::TableSummary | PlotPart::TableGrandSummary => {
            "table.cell".to_string()
        }
        PlotPart::TableFootnote => "table.footnote".to_string(),
        PlotPart::TableRule => "table.rules".to_string(),
        // Styled by data mappings, not the chrome theme — or, for the
        // rail band, not visible at all.
        PlotPart::Graticule | PlotPart::AxisRail => return None,
    })
}

/// The part a free-text anatomical slot draws.
///
/// Title, subtitle and caption are the same shape of thing at plot and
/// composition level, so both draw loops route through here rather than
/// each carrying its own match.
pub fn text_slot_part(slot: Slot) -> PlotPart {
    match slot {
        Slot::Subtitle => PlotPart::Subtitle,
        Slot::Caption => PlotPart::Caption,
        _ => PlotPart::Title,
    }
}

/// The `(channel, side)` coordinate the theme files a region's axis chrome
/// under — the pair
/// [`Sided::resolve`](crate::plot::theme::cascade::Sided::resolve) and
/// [`Theme::resolved_axis`](crate::plot::theme::Theme::resolved_axis) take.
///
/// This is why there is no `ElementRef` type and no `"axis.text.x"` string
/// scheme: `region` plus `part` already *is* a theme address, and this turns
/// it into the coordinates the theme indexes by.
pub fn theme_channel_side(slot: Slot) -> Option<(u8, u8)> {
    Some(match slot {
        Slot::AxisBottom | Slot::AxisBottomTitle | Slot::StripBottom => (0, 0),
        Slot::AxisTop | Slot::AxisTopTitle | Slot::StripTop => (0, 1),
        Slot::AxisLeft | Slot::AxisLeftTitle | Slot::StripLeft => (1, 0),
        Slot::AxisRight | Slot::AxisRightTitle | Slot::StripRight => (1, 1),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::{Point, Rect};
    use crate::path::FillRule;
    use crate::pick::{PickIndex, PickScope};
    use crate::primitives;

    /// Record one rect inside `scopes` and read the theme path a hit
    /// on it maps to.
    fn path_for(scopes: &[PickScope]) -> Option<String> {
        let mut ix = PickIndex::new();
        for scope in scopes {
            ix.push_scope(scope);
        }
        ix.record_fill(
            FillRule::NonZero,
            crate::geometry::Affine::IDENTITY,
            &primitives::rect(Rect::new(0.0, 0.0, 10.0, 10.0)),
            crate::pick::PickId::Skip,
        );
        for _ in scopes {
            ix.pop_scope();
        }
        let hits = ix.hits_at(Point::new(5.0, 5.0));
        let hit = hits.first()?;
        theme_path(&PlotPath::new(hit.path))
    }

    #[test]
    fn axis_parts_address_by_channel_and_side() {
        let scopes = [
            region_scope(Slot::AxisBottom),
            axis_scope(None, Some("x")),
            part_scope(PlotPart::AxisTickLabel),
        ];
        assert_eq!(path_for(&scopes).as_deref(), Some("axis.text.x.bottom"));

        let scopes = [
            region_scope(Slot::AxisRightTitle),
            axis_scope(None, Some("y")),
            part_scope(PlotPart::AxisTitle),
        ];
        assert_eq!(path_for(&scopes).as_deref(), Some("axis.title.y.right"));

        let scopes = [
            region_scope(Slot::AxisLeft),
            axis_scope(None, Some("y")),
            part_scope(PlotPart::AxisMinorTick),
        ];
        assert_eq!(
            path_for(&scopes).as_deref(),
            Some("axis.ticks_minor.y.left")
        );
    }

    #[test]
    fn grid_lines_take_their_channel_from_the_part() {
        let scopes = [
            region_scope(Slot::Panel),
            part_scope_for_channel(PlotPart::GridMajor, 1),
        ];
        assert_eq!(path_for(&scopes).as_deref(), Some("panel.grid.major.y"));

        let scopes = [
            region_scope(Slot::Panel),
            part_scope_for_channel(PlotPart::GridMinor, 0),
        ];
        assert_eq!(path_for(&scopes).as_deref(), Some("panel.grid.minor.x"));
    }

    #[test]
    fn chrome_parts_map_to_their_theme_slots() {
        let cases: &[(Slot, PlotPart, &str)] = &[
            (Slot::Title, PlotPart::Title, "plot.title"),
            (Slot::Caption, PlotPart::Caption, "plot.caption"),
            (Slot::Background, PlotPart::Background, "plot.background"),
            (Slot::Panel, PlotPart::PanelBackground, "panel.background"),
            (Slot::Panel, PlotPart::PanelOutline, "panel.border"),
            (
                Slot::StripTop,
                PlotPart::StripBackground,
                "strip.background.x.top",
            ),
            (Slot::StripLeft, PlotPart::StripLabel, "strip.text.y.left"),
        ];
        for &(slot, part, want) in cases {
            let scopes = [region_scope(slot), part_scope(part)];
            assert_eq!(path_for(&scopes).as_deref(), Some(want), "{part:?}");
        }
    }

    #[test]
    fn legend_parts_stay_inside_the_legend_tree() {
        let cases: &[(PlotPart, &str)] = &[
            (PlotPart::LegendBackground, "legend.background"),
            (PlotPart::LegendTitle, "legend.title"),
            (PlotPart::LegendKeyFrame, "legend.key.frame"),
            (PlotPart::LegendKey, "legend.key"),
            (PlotPart::LegendLabel, "legend.axis.text"),
            (PlotPart::ColorbarBar, "legend.bar"),
        ];
        for &(part, want) in cases {
            let scopes = [legend_scope(0, "fill"), part_scope(part)];
            assert_eq!(path_for(&scopes).as_deref(), Some(want), "{part:?}");
        }

        // Axis chrome drawn inside a legend addresses the legend's own
        // axis component, not the plot's axes.
        let scopes = [legend_scope(0, "fill"), part_scope(PlotPart::AxisTick)];
        assert_eq!(path_for(&scopes).as_deref(), Some("legend.axis.ticks"));
        let scopes = [legend_scope(0, "fill"), part_scope(PlotPart::AxisTitle)];
        assert_eq!(path_for(&scopes).as_deref(), Some("legend.title"));
    }

    #[test]
    fn data_marks_have_no_theme_path() {
        let scopes = [region_scope(Slot::Panel), geom_scope(GeomId::new(0))];
        assert_eq!(path_for(&scopes), None);
    }
}
