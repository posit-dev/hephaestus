//! A visitor over every [`ThemeColor`] a theme holds — used by the
//! YAML loader to validate named-color references once a produced
//! theme is merged, since parsing is base-less there.

use super::geom::GeomTheme;
use super::legend::LegendTheme;
use super::plot::PlotTheme;
use super::table::{TableCellTheme, TableRules, TableTheme};
use super::{
    AxisTheme, Element, LineElement, PerAxis, PerChannel, RectElement, Sided, TextElement, Theme,
    ThemeColor,
};

/// Call `f` on every [`ThemeColor`] reachable from `theme`: palette
/// definitions, every element slot's colors, geom defaults, table
/// cells and rules, and the rich-text style sheet.
pub(crate) fn for_each_theme_color(theme: &Theme, f: &mut dyn FnMut(&ThemeColor)) {
    for def in theme.palette.named.values() {
        walk_color(def, f);
    }
    walk_text_element(&theme.text, f);
    walk_line_element(&theme.line, f);
    walk_rect_element(&theme.rect, f);
    walk_slot(&theme.title, walk_text_element, f);
    walk_slot(&theme.subtitle, walk_text_element, f);
    walk_slot(&theme.caption, walk_text_element, f);
    walk_slot(&theme.background, walk_rect_element, f);
    walk_plot(&theme.plot, f);
    walk_table(&theme.table, f);
    for (_, delta) in theme.rich_text.iter() {
        for color in [
            &delta.color,
            &delta.text_stroke,
            &delta.background,
            &delta.border_color,
        ]
        .into_iter()
        .flatten()
        {
            walk_color(color, f);
        }
    }
}

/// A color's own references (mix components, alpha inner).
fn walk_color(color: &ThemeColor, f: &mut dyn FnMut(&ThemeColor)) {
    f(color);
    match color {
        ThemeColor::Mix(a, b, _, _) => {
            walk_color(a, f);
            walk_color(b, f);
        }
        ThemeColor::Alpha(inner, _) => walk_color(inner, f),
        _ => {}
    }
}

/// A slot's content, when `Set`.
fn walk_slot<T>(
    slot: &Element<T>,
    walk: impl Fn(&T, &mut dyn FnMut(&ThemeColor)),
    f: &mut dyn FnMut(&ThemeColor),
) {
    if let Element::Set(v) = slot {
        walk(v, f);
    }
}

/// A text element's colors.
fn walk_text_element(el: &TextElement, f: &mut dyn FnMut(&ThemeColor)) {
    for color in [&el.color, &el.text_stroke].into_iter().flatten() {
        walk_color(color, f);
    }
}

/// A line element's color.
fn walk_line_element(el: &LineElement, f: &mut dyn FnMut(&ThemeColor)) {
    if let Some(color) = &el.color {
        walk_color(color, f);
    }
}

/// A rect element's colors, per-side border colors included.
fn walk_rect_element(el: &RectElement, f: &mut dyn FnMut(&ThemeColor)) {
    for color in [&el.fill, &el.color].into_iter().flatten() {
        walk_color(color, f);
    }
    if let Some(sides) = &el.border_colors {
        for color in sides.iter().flatten() {
            walk_color(color, f);
        }
    }
}

/// An axis theme's element slots.
fn walk_axis(axis: &AxisTheme, f: &mut dyn FnMut(&ThemeColor)) {
    walk_slot(&axis.title, walk_text_element, f);
    walk_slot(&axis.text, walk_text_element, f);
    walk_slot(&axis.line, walk_line_element, f);
    walk_slot(&axis.ticks, walk_line_element, f);
    walk_slot(&axis.ticks_minor, walk_line_element, f);
}

/// A `PerAxis` cascade's layers.
fn walk_per_axis(per_axis: &PerAxis, f: &mut dyn FnMut(&ThemeColor)) {
    walk_axis(&per_axis.all, f);
    for (ch, channel) in per_axis.by_channel.iter().enumerate() {
        walk_axis(channel, f);
        for cell in &per_axis.by_channel_side[ch] {
            walk_axis(cell, f);
        }
    }
}

/// A `PerChannel` container's slots.
fn walk_per_channel(channel: &PerChannel<LineElement>, f: &mut dyn FnMut(&ThemeColor)) {
    walk_slot(&channel.all, walk_line_element, f);
    for slot in &channel.by_channel {
        walk_slot(slot, walk_line_element, f);
    }
}

/// A `Sided` container's slots.
fn walk_sided<T>(
    sided: &Sided<T>,
    walk: impl Fn(&T, &mut dyn FnMut(&ThemeColor)) + Copy,
    f: &mut dyn FnMut(&ThemeColor),
) {
    walk_slot(&sided.all, walk, f);
    for (ch, slot) in sided.by_channel.iter().enumerate() {
        walk_slot(slot, walk, f);
        for cell in &sided.by_channel_side[ch] {
            walk_slot(cell, walk, f);
        }
    }
}

/// A legend's colors.
fn walk_legend(legend: &LegendTheme, f: &mut dyn FnMut(&ThemeColor)) {
    walk_slot(&legend.background, walk_rect_element, f);
    walk_slot(&legend.title, walk_text_element, f);
    walk_axis(&legend.axis, f);
    walk_slot(&legend.key.frame, walk_rect_element, f);
    walk_slot(&legend.bar.frame, walk_rect_element, f);
}

/// The plot sub-theme's colors.
fn walk_plot(plot: &PlotTheme, f: &mut dyn FnMut(&ThemeColor)) {
    walk_slot(&plot.panel_background, walk_rect_element, f);
    walk_slot(&plot.panel_border, walk_rect_element, f);
    walk_per_channel(&plot.panel_grid_major, f);
    walk_per_channel(&plot.panel_grid_minor, f);
    walk_per_axis(&plot.axis, f);
    walk_legend(&plot.legend, f);
    for variant in plot.legend_variants.values() {
        walk_legend(variant, f);
    }
    walk_sided(&plot.strip_background, walk_rect_element, f);
    walk_sided(&plot.strip_text, walk_text_element, f);
    walk_geom(&plot.geom, f);
}

/// The geom defaults' colors.
fn walk_geom(geom: &GeomTheme, f: &mut dyn FnMut(&ThemeColor)) {
    for color in [&geom.point.fill, &geom.point.stroke].into_iter().flatten() {
        walk_color(color, f);
    }
    for line in [&geom.line, &geom.segment, &geom.bspline] {
        if let Some(color) = &line.stroke {
            walk_color(color, f);
        }
    }
    for shape in [
        &geom.polygon,
        &geom.rect,
        &geom.ellipse,
        &geom.wedge,
        &geom.ribbon,
        &geom.ribbon_bspline,
    ] {
        for color in [&shape.fill, &shape.stroke].into_iter().flatten() {
            walk_color(color, f);
        }
    }
    for color in [
        &geom.text.fill,
        &geom.text.bg_fill,
        &geom.text.bg_stroke,
        &geom.text.text_stroke,
    ]
    .into_iter()
    .flatten()
    {
        walk_color(color, f);
    }
    for color in [&geom.text_path.fill, &geom.text_path.text_stroke]
        .into_iter()
        .flatten()
    {
        walk_color(color, f);
    }
    let fit = &geom.text_fit;
    for color in [&fit.fill, &fit.bg_fill, &fit.bg_stroke, &fit.text_stroke]
        .into_iter()
        .flatten()
    {
        walk_color(color, f);
    }
}

/// A table cell theme's colors.
fn walk_cell(cell: &TableCellTheme, f: &mut dyn FnMut(&ThemeColor)) {
    walk_slot(&cell.text, walk_text_element, f);
    walk_slot(&cell.background, walk_rect_element, f);
}

/// The table rules' colors.
fn walk_rules(rules: &TableRules, f: &mut dyn FnMut(&ThemeColor)) {
    for region in [
        &rules.all,
        &rules.header,
        &rules.labels,
        &rules.stub,
        &rules.body,
        &rules.summary,
        &rules.grand_summary,
        &rules.footer,
        &rules.row_group,
    ] {
        walk_slot(&region.horizontal, walk_line_element, f);
        walk_slot(&region.vertical, walk_line_element, f);
        walk_slot(&region.frame, walk_rect_element, f);
    }
}

/// The table sub-theme's colors.
fn walk_table(table: &TableTheme, f: &mut dyn FnMut(&ThemeColor)) {
    walk_slot(&table.title, walk_text_element, f);
    walk_slot(&table.subtitle, walk_text_element, f);
    walk_slot(&table.caption, walk_text_element, f);
    walk_slot(&table.footnote, walk_text_element, f);
    for cell in [
        &table.heading.all,
        &table.heading.spanner,
        &table.heading.column_label,
        &table.heading.stub_head,
    ] {
        walk_cell(cell, f);
    }
    for alternating in [&table.body, &table.columns] {
        walk_cell(&alternating.all, f);
        walk_cell(&alternating.odd, f);
        walk_cell(&alternating.even, f);
    }
    for cell in [
        &table.stub,
        &table.row_group,
        &table.summary,
        &table.grand_summary,
    ] {
        walk_cell(cell, f);
    }
    walk_rules(&table.rules, f);
}
