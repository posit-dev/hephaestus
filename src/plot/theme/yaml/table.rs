//! The `table` section: cell themes, the heading / body / stub
//! cascades, region rules, and the padding / alignment fields.
//! Parsing produces the sparse part types — what the file states,
//! nothing more.

use serde_yaml::Value;

use super::element::{parse_line_element, parse_rect_element, parse_slot, parse_text_element};
use super::error::Result;
use super::scalar;
use super::value::{self, Map};
use crate::plot::theme::table::{
    RegionRulesPart, TableCellThemePart, TableHeadingPart, TableRulesPart,
};
use crate::plot::theme::{Alternating, Element, Palette, TableThemePart};

/// Blank a cell theme part's element slots — padding is inert once
/// nothing draws.
fn blank_cell(cell: &mut TableCellThemePart) {
    cell.text = Some(Element::Blank);
    cell.background = Some(Element::Blank);
}

/// Blank a heading cascade part at every layer.
fn blank_heading(heading: &mut TableHeadingPart) {
    for cell in [
        &mut heading.all,
        &mut heading.spanner,
        &mut heading.column_label,
        &mut heading.stub_head,
    ] {
        blank_cell(cell.get_or_insert_with(Default::default));
    }
}

/// Blank an alternating cascade part at every layer.
fn blank_alternating(alternating: &mut Alternating<TableCellThemePart>) {
    blank_cell(&mut alternating.all);
    blank_cell(&mut alternating.odd);
    blank_cell(&mut alternating.even);
}

/// Blank a region part's three rule slots.
fn blank_region_rules(rules: &mut RegionRulesPart) {
    rules.horizontal = Some(Element::Blank);
    rules.vertical = Some(Element::Blank);
    rules.frame = Some(Element::Blank);
}

/// Blank every region in a `TableRulesPart`.
fn blank_rules(rules: &mut TableRulesPart) {
    for region in [
        &mut rules.all,
        &mut rules.header,
        &mut rules.labels,
        &mut rules.stub,
        &mut rules.body,
        &mut rules.summary,
        &mut rules.grand_summary,
        &mut rules.footer,
        &mut rules.row_group,
    ] {
        blank_region_rules(region.get_or_insert_with(Default::default));
    }
}

/// Blank every element slot in the table sub-theme part.
fn blank_table(table: &mut TableThemePart) {
    table.title = Some(Element::Blank);
    table.subtitle = Some(Element::Blank);
    table.caption = Some(Element::Blank);
    table.footnote = Some(Element::Blank);
    blank_heading(table.heading.get_or_insert_with(Default::default));
    blank_alternating(table.body.get_or_insert_with(Default::default));
    blank_alternating(table.columns.get_or_insert_with(Default::default));
    blank_cell(table.stub.get_or_insert_with(Default::default));
    blank_cell(table.row_group.get_or_insert_with(Default::default));
    blank_cell(table.summary.get_or_insert_with(Default::default));
    blank_cell(table.grand_summary.get_or_insert_with(Default::default));
    blank_rules(table.rules.get_or_insert_with(Default::default));
}

/// The `table` section.
pub(crate) fn parse_table(
    table: &mut TableThemePart,
    value: &Value,
    palette: &Palette,
) -> Result<()> {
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
            *slot = Some(parse_slot(
                v,
                palette,
                &format!("table.{key}"),
                parse_text_element,
            )?);
        }
    }
    if let Some(v) = map.take("heading")? {
        parse_heading(
            table.heading.get_or_insert_with(Default::default),
            v,
            palette,
        )?;
    }
    for (key, alternating) in [("body", &mut table.body), ("columns", &mut table.columns)] {
        if let Some(v) = map.take(key)? {
            parse_alternating(
                alternating.get_or_insert_with(Default::default),
                v,
                palette,
                &format!("table.{key}"),
            )?;
        }
    }
    for (key, cell) in [
        ("stub", &mut table.stub),
        ("row_group", &mut table.row_group),
        ("summary", &mut table.summary),
        ("grand_summary", &mut table.grand_summary),
    ] {
        if let Some(v) = map.take(key)? {
            parse_cell_theme(
                cell.get_or_insert_with(Default::default),
                v,
                palette,
                &format!("table.{key}"),
            )?;
        }
    }
    if let Some(v) = map.take("rules")? {
        parse_rules(table.rules.get_or_insert_with(Default::default), v, palette)?;
    }
    for (key, slot) in [
        ("cell_padding", &mut table.cell_padding),
        ("title_padding", &mut table.title_padding),
        ("subtitle_padding", &mut table.subtitle_padding),
        ("caption_padding", &mut table.caption_padding),
        ("footnote_padding", &mut table.footnote_padding),
    ] {
        if let Some(v) = map.take(key)? {
            let parsed = scalar::parse_margin_part(v, &format!("table.{key}"))?;
            *slot = Some(match slot {
                Some(existing) => parsed.cascade(existing),
                None => parsed,
            });
        }
    }
    if let Some(v) = map.take("halign")? {
        table.halign = Some(scalar::parse_halign(v, "table.halign")?);
    }
    if let Some(v) = map.take("valign")? {
        table.valign = Some(scalar::parse_valign(v, "table.valign")?);
    }
    if let Some(v) = map.take("spanner_gap")? {
        table.spanner_gap = Some(scalar::parse_length(v, "table.spanner_gap")?);
    }
    map.finish()?;
    Ok(())
}

/// A `TableCellThemePart`: `blank` hides text and background; a map
/// parses `text` / `background` per field and `padding` per side.
fn parse_cell_theme(
    cell: &mut TableCellThemePart,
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
        cell.text = Some(parse_slot(
            v,
            palette,
            &format!("{path}.text"),
            parse_text_element,
        )?);
    }
    if let Some(v) = map.take("background")? {
        cell.background = Some(parse_slot(
            v,
            palette,
            &format!("{path}.background"),
            parse_rect_element,
        )?);
    }
    match map.take_resettable("padding")? {
        value::Taken::Absent => {}
        value::Taken::Reset => cell.padding = Some(None),
        value::Taken::Value(v) => {
            let parsed = scalar::parse_margin_part(v, &format!("{path}.padding"))?;
            cell.padding = Some(Some(match cell.padding {
                Some(Some(existing)) => parsed.cascade(&existing),
                _ => parsed,
            }));
        }
    }
    map.finish()?;
    Ok(())
}

/// The heading-block cascade: `{ all, spanner, column_label,
/// stub_head }`.
fn parse_heading(heading: &mut TableHeadingPart, value: &Value, palette: &Palette) -> Result<()> {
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
            parse_cell_theme(
                cell.get_or_insert_with(Default::default),
                v,
                palette,
                &format!("table.heading.{key}"),
            )?;
        }
    }
    map.finish()?;
    Ok(())
}

/// An `Alternating<TableCellThemePart>`: `{ all, odd, even }`.
fn parse_alternating(
    alternating: &mut Alternating<TableCellThemePart>,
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
    rules: &mut RegionRulesPart,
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
        rules.horizontal = Some(parse_slot(
            v,
            palette,
            &format!("{path}.horizontal"),
            parse_line_element,
        )?);
    }
    if let Some(v) = map.take("vertical")? {
        rules.vertical = Some(parse_slot(
            v,
            palette,
            &format!("{path}.vertical"),
            parse_line_element,
        )?);
    }
    if let Some(v) = map.take("frame")? {
        rules.frame = Some(parse_slot(
            v,
            palette,
            &format!("{path}.frame"),
            parse_rect_element,
        )?);
    }
    map.finish()?;
    Ok(())
}

/// The `table.rules` map: one `RegionRulesPart` per region.
fn parse_rules(rules: &mut TableRulesPart, value: &Value, palette: &Palette) -> Result<()> {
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
            parse_region_rules(
                region.get_or_insert_with(Default::default),
                v,
                palette,
                &format!("table.rules.{key}"),
            )?;
        }
    }
    map.finish()?;
    Ok(())
}
