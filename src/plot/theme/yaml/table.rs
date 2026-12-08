//! The `table` section: cell themes, the heading / body / stub
//! cascades, region rules, and the padding / alignment fields.

use serde_yaml::Value;

use super::element::{merge_slot, parse_line_element, parse_rect_element, parse_text_element};
use super::error::Result;
use super::scalar;
use super::value::{self, Map};
use crate::plot::theme::{
    Alternating, Element, Palette, RegionRules, TableCellTheme, TableHeading, TableRules,
    TableTheme,
};

/// Blank a cell theme's element slots — padding is inert once nothing
/// draws.
fn blank_cell(cell: &mut TableCellTheme) {
    cell.text = Element::Blank;
    cell.background = Element::Blank;
}

/// Blank a heading cascade at every layer.
fn blank_heading(heading: &mut TableHeading) {
    blank_cell(&mut heading.all);
    blank_cell(&mut heading.spanner);
    blank_cell(&mut heading.column_label);
    blank_cell(&mut heading.stub_head);
}

/// Blank an alternating cascade at every layer.
fn blank_alternating(alternating: &mut Alternating<TableCellTheme>) {
    blank_cell(&mut alternating.all);
    blank_cell(&mut alternating.odd);
    blank_cell(&mut alternating.even);
}

/// Blank a region's three rule slots.
fn blank_region_rules(rules: &mut RegionRules) {
    rules.horizontal = Element::Blank;
    rules.vertical = Element::Blank;
    rules.frame = Element::Blank;
}

/// Blank every region in a `TableRules`.
fn blank_rules(rules: &mut TableRules) {
    blank_region_rules(&mut rules.all);
    blank_region_rules(&mut rules.header);
    blank_region_rules(&mut rules.labels);
    blank_region_rules(&mut rules.stub);
    blank_region_rules(&mut rules.body);
    blank_region_rules(&mut rules.summary);
    blank_region_rules(&mut rules.grand_summary);
    blank_region_rules(&mut rules.footer);
    blank_region_rules(&mut rules.row_group);
}

/// Blank every element slot in the table sub-theme.
fn blank_table(table: &mut TableTheme) {
    table.title = Element::Blank;
    table.subtitle = Element::Blank;
    table.caption = Element::Blank;
    table.footnote = Element::Blank;
    blank_heading(&mut table.heading);
    blank_alternating(&mut table.body);
    blank_alternating(&mut table.columns);
    blank_cell(&mut table.stub);
    blank_cell(&mut table.row_group);
    blank_cell(&mut table.summary);
    blank_cell(&mut table.grand_summary);
    blank_rules(&mut table.rules);
}

/// The `table` section.
pub(crate) fn parse_table(table: &mut TableTheme, value: &Value, palette: &Palette) -> Result<()> {
    if matches!(value, Value::String(s) if s == "blank") {
        blank_table(table);
        return Ok(());
    }
    let mut map = Map::track("table", value)?;
    if map.take_bool("blank")? == Some(true) {
        blank_table(table);
    }
    for (key, slot) in [
        ("title", &mut table.title),
        ("subtitle", &mut table.subtitle),
        ("caption", &mut table.caption),
        ("footnote", &mut table.footnote),
    ] {
        if let Some(v) = map.take(key)? {
            merge_slot(
                slot,
                v,
                palette,
                &format!("table.{key}"),
                parse_text_element,
            )?;
        }
    }
    if let Some(v) = map.take("heading")? {
        parse_heading(&mut table.heading, v, palette)?;
    }
    for (key, alternating) in [("body", &mut table.body), ("columns", &mut table.columns)] {
        if let Some(v) = map.take(key)? {
            parse_alternating(alternating, v, palette, &format!("table.{key}"))?;
        }
    }
    for (key, cell) in [
        ("stub", &mut table.stub),
        ("row_group", &mut table.row_group),
        ("summary", &mut table.summary),
        ("grand_summary", &mut table.grand_summary),
    ] {
        if let Some(v) = map.take(key)? {
            parse_cell_theme(cell, v, palette, &format!("table.{key}"))?;
        }
    }
    if let Some(v) = map.take("rules")? {
        parse_rules(&mut table.rules, v, palette)?;
    }
    for (key, slot) in [
        ("cell_padding", &mut table.cell_padding),
        ("title_padding", &mut table.title_padding),
        ("subtitle_padding", &mut table.subtitle_padding),
        ("caption_padding", &mut table.caption_padding),
        ("footnote_padding", &mut table.footnote_padding),
    ] {
        if let Some(v) = map.take(key)? {
            *slot = scalar::parse_margin_part(v, &format!("table.{key}"))?.collapse(*slot);
        }
    }
    if let Some(v) = map.take("halign")? {
        table.halign = scalar::parse_halign(v, "table.halign")?;
    }
    if let Some(v) = map.take("valign")? {
        table.valign = scalar::parse_valign(v, "table.valign")?;
    }
    if let Some(v) = map.take("spanner_gap")? {
        table.spanner_gap = scalar::parse_length(v, "table.spanner_gap")?;
    }
    map.finish()?;
    Ok(())
}

/// A `TableCellTheme`: `blank` hides text and background; a map
/// merges `text` / `background` per field and `padding` per side.
fn parse_cell_theme(
    cell: &mut TableCellTheme,
    value: &Value,
    palette: &Palette,
    path: &str,
) -> Result<()> {
    if matches!(value, Value::String(s) if s == "blank") {
        blank_cell(cell);
        return Ok(());
    }
    let mut map = Map::track(path, value)?;
    if map.take_bool("blank")? == Some(true) {
        blank_cell(cell);
    }
    if let Some(v) = map.take("text")? {
        merge_slot(
            &mut cell.text,
            v,
            palette,
            &format!("{path}.text"),
            parse_text_element,
        )?;
    }
    if let Some(v) = map.take("background")? {
        merge_slot(
            &mut cell.background,
            v,
            palette,
            &format!("{path}.background"),
            parse_rect_element,
        )?;
    }
    match map.take_resettable("padding")? {
        value::Taken::Absent => {}
        value::Taken::Reset => cell.padding = None,
        value::Taken::Value(v) => {
            let part = scalar::parse_margin_part(v, &format!("{path}.padding"))?;
            cell.padding = Some(match cell.padding {
                Some(existing) => part.cascade(&existing),
                None => part,
            });
        }
    }
    map.finish()?;
    Ok(())
}

/// The heading-block cascade: `{ all, spanner, column_label,
/// stub_head }`.
fn parse_heading(heading: &mut TableHeading, value: &Value, palette: &Palette) -> Result<()> {
    if matches!(value, Value::String(s) if s == "blank") {
        blank_heading(heading);
        return Ok(());
    }
    let mut map = Map::track("table.heading", value)?;
    if map.take_bool("blank")? == Some(true) {
        blank_heading(heading);
    }
    for (key, cell) in [
        ("all", &mut heading.all),
        ("spanner", &mut heading.spanner),
        ("column_label", &mut heading.column_label),
        ("stub_head", &mut heading.stub_head),
    ] {
        if let Some(v) = map.take(key)? {
            parse_cell_theme(cell, v, palette, &format!("table.heading.{key}"))?;
        }
    }
    map.finish()?;
    Ok(())
}

/// An `Alternating<TableCellTheme>`: `{ all, odd, even }`.
fn parse_alternating(
    alternating: &mut Alternating<TableCellTheme>,
    value: &Value,
    palette: &Palette,
    path: &str,
) -> Result<()> {
    if matches!(value, Value::String(s) if s == "blank") {
        blank_alternating(alternating);
        return Ok(());
    }
    let mut map = Map::track(path, value)?;
    if map.take_bool("blank")? == Some(true) {
        blank_alternating(alternating);
    }
    for (key, cell) in [
        ("all", &mut alternating.all),
        ("odd", &mut alternating.odd),
        ("even", &mut alternating.even),
    ] {
        if let Some(v) = map.take(key)? {
            parse_cell_theme(cell, v, palette, &format!("{path}.{key}"))?;
        }
    }
    map.finish()?;
    Ok(())
}

/// One region's rules: `horizontal` / `vertical` interiors and the
/// per-side `frame`.
fn parse_region_rules(
    rules: &mut RegionRules,
    value: &Value,
    palette: &Palette,
    path: &str,
) -> Result<()> {
    if matches!(value, Value::String(s) if s == "blank") {
        blank_region_rules(rules);
        return Ok(());
    }
    let mut map = Map::track(path, value)?;
    if map.take_bool("blank")? == Some(true) {
        blank_region_rules(rules);
    }
    if let Some(v) = map.take("horizontal")? {
        merge_slot(
            &mut rules.horizontal,
            v,
            palette,
            &format!("{path}.horizontal"),
            parse_line_element,
        )?;
    }
    if let Some(v) = map.take("vertical")? {
        merge_slot(
            &mut rules.vertical,
            v,
            palette,
            &format!("{path}.vertical"),
            parse_line_element,
        )?;
    }
    if let Some(v) = map.take("frame")? {
        merge_slot(
            &mut rules.frame,
            v,
            palette,
            &format!("{path}.frame"),
            parse_rect_element,
        )?;
    }
    map.finish()?;
    Ok(())
}

/// The `table.rules` map: one `RegionRules` per region.
fn parse_rules(rules: &mut TableRules, value: &Value, palette: &Palette) -> Result<()> {
    if matches!(value, Value::String(s) if s == "blank") {
        blank_rules(rules);
        return Ok(());
    }
    let mut map = Map::track("table.rules", value)?;
    if map.take_bool("blank")? == Some(true) {
        blank_rules(rules);
    }
    for (key, region) in [
        ("all", &mut rules.all),
        ("header", &mut rules.header),
        ("labels", &mut rules.labels),
        ("stub", &mut rules.stub),
        ("body", &mut rules.body),
        ("summary", &mut rules.summary),
        ("grand_summary", &mut rules.grand_summary),
        ("footer", &mut rules.footer),
        ("row_group", &mut rules.row_group),
    ] {
        if let Some(v) = map.take(key)? {
            parse_region_rules(region, v, palette, &format!("table.rules.{key}"))?;
        }
    }
    map.finish()?;
    Ok(())
}
