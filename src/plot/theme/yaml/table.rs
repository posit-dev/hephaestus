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

/// The cell layers a subtree-blank expansion fills, and the
/// resolution chains they sit in — mirroring
/// `TableTheme::resolved_cell`, whose `over()` lets a `Blank` at any
/// layer veto the whole chain. A chain the document states a slot on
/// is an exemption: none of its layers may be blanked, or the blank
/// would veto the exemption. Every other chain gets all its
/// non-exempt layers blanked, so no cell falls through to the base.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum CellLayer {
    HeadingAll,
    Spanner,
    ColumnLabel,
    StubHead,
    BodyAll,
    BodyOdd,
    BodyEven,
    ColOdd,
    ColEven,
    Stub,
    RowGroup,
    Summary,
    GrandSummary,
}

/// The cell chains, most specific layer first.
const CELL_CHAINS: &[&[CellLayer]] = &[
    &[CellLayer::Spanner, CellLayer::HeadingAll],
    &[CellLayer::ColumnLabel, CellLayer::HeadingAll],
    &[CellLayer::StubHead, CellLayer::HeadingAll],
    &[CellLayer::BodyOdd, CellLayer::ColOdd, CellLayer::BodyAll],
    &[CellLayer::BodyOdd, CellLayer::ColEven, CellLayer::BodyAll],
    &[CellLayer::BodyEven, CellLayer::ColOdd, CellLayer::BodyAll],
    &[CellLayer::BodyEven, CellLayer::ColEven, CellLayer::BodyAll],
    &[CellLayer::Stub, CellLayer::BodyOdd, CellLayer::BodyAll],
    &[CellLayer::Stub, CellLayer::BodyEven, CellLayer::BodyAll],
    &[CellLayer::RowGroup, CellLayer::BodyAll],
    &[CellLayer::Summary, CellLayer::BodyAll],
    &[
        CellLayer::GrandSummary,
        CellLayer::Summary,
        CellLayer::BodyAll,
    ],
];

/// The layers to blank: every layer of every chain that states
/// nothing, except layers shared with a stated (exempt) chain.
fn layers_to_blank<L: Copy + Eq>(chains: &[&[L]], stated: impl Fn(L) -> bool) -> Vec<L> {
    let exempt: Vec<L> = chains
        .iter()
        .filter(|chain| chain.iter().any(|&l| stated(l)))
        .flat_map(|chain| chain.iter().copied())
        .collect();
    let mut out = Vec::new();
    for chain in chains {
        if chain.iter().any(|&l| stated(l)) {
            continue;
        }
        for &layer in chain.iter() {
            if !exempt.contains(&layer) && !out.contains(&layer) {
                out.push(layer);
            }
        }
    }
    out
}

/// A cell layer's part, materializing the containers on the path.
fn cell_layer_mut(table: &mut TableThemePart, layer: CellLayer) -> &mut TableCellThemePart {
    use CellLayer::*;
    match layer {
        HeadingAll => table
            .heading
            .get_or_insert_with(Default::default)
            .all
            .get_or_insert_with(Default::default),
        Spanner => table
            .heading
            .get_or_insert_with(Default::default)
            .spanner
            .get_or_insert_with(Default::default),
        ColumnLabel => table
            .heading
            .get_or_insert_with(Default::default)
            .column_label
            .get_or_insert_with(Default::default),
        StubHead => table
            .heading
            .get_or_insert_with(Default::default)
            .stub_head
            .get_or_insert_with(Default::default),
        BodyAll => &mut table.body.get_or_insert_with(Default::default).all,
        BodyOdd => &mut table.body.get_or_insert_with(Default::default).odd,
        BodyEven => &mut table.body.get_or_insert_with(Default::default).even,
        ColOdd => &mut table.columns.get_or_insert_with(Default::default).odd,
        ColEven => &mut table.columns.get_or_insert_with(Default::default).even,
        Stub => table.stub.get_or_insert_with(Default::default),
        RowGroup => table.row_group.get_or_insert_with(Default::default),
        Summary => table.summary.get_or_insert_with(Default::default),
        GrandSummary => table.grand_summary.get_or_insert_with(Default::default),
    }
}

/// Read-only [`cell_layer_mut`]; a missing container states nothing.
fn cell_layer(table: &TableThemePart, layer: CellLayer) -> Option<&TableCellThemePart> {
    use CellLayer::*;
    match layer {
        HeadingAll => table.heading.as_ref()?.all.as_ref(),
        Spanner => table.heading.as_ref()?.spanner.as_ref(),
        ColumnLabel => table.heading.as_ref()?.column_label.as_ref(),
        StubHead => table.heading.as_ref()?.stub_head.as_ref(),
        BodyAll => table.body.as_ref().map(|a| &a.all),
        BodyOdd => table.body.as_ref().map(|a| &a.odd),
        BodyEven => table.body.as_ref().map(|a| &a.even),
        ColOdd => table.columns.as_ref().map(|a| &a.odd),
        ColEven => table.columns.as_ref().map(|a| &a.even),
        Stub => table.stub.as_ref(),
        RowGroup => table.row_group.as_ref(),
        Summary => table.summary.as_ref(),
        GrandSummary => table.grand_summary.as_ref(),
    }
}

/// Blank every unstated cell slot in the table sub-theme part,
/// exemption-aware per [`CELL_CHAINS`].
fn blank_table_cells(table: &mut TableThemePart) {
    let text_blank = layers_to_blank(CELL_CHAINS, |l| {
        cell_layer(table, l).is_some_and(|c| c.text.is_some())
    });
    for layer in text_blank {
        cell_layer_mut(table, layer).text = Some(Element::Blank);
    }
    let background_blank = layers_to_blank(CELL_CHAINS, |l| {
        cell_layer(table, l).is_some_and(|c| c.background.is_some())
    });
    for layer in background_blank {
        cell_layer_mut(table, layer).background = Some(Element::Blank);
    }
}

/// Blank a heading cascade part's unstated slots, exemption-aware:
/// a slot stated at `all` covers every heading cell; a slot stated
/// on one leaf leaves the other leaves to be blanked.
fn blank_heading(heading: &mut TableHeadingPart) {
    let (all_text, all_background) = match heading.all.as_ref() {
        Some(a) => (a.text.is_some(), a.background.is_some()),
        None => (false, false),
    };
    for leaf in [
        &mut heading.spanner,
        &mut heading.column_label,
        &mut heading.stub_head,
    ] {
        let leaf = leaf.get_or_insert_with(Default::default);
        if !all_text && leaf.text.is_none() {
            leaf.text = Some(Element::Blank);
        }
        if !all_background && leaf.background.is_none() {
            leaf.background = Some(Element::Blank);
        }
    }
}

/// Blank an alternating cascade part's unstated parity layers,
/// exemption-aware in the same way as [`blank_heading`].
fn blank_alternating(alternating: &mut Alternating<TableCellThemePart>) {
    for parity in [&mut alternating.odd, &mut alternating.even] {
        if !alternating.all.text.is_some() && parity.text.is_none() {
            parity.text = Some(Element::Blank);
        }
        if !alternating.all.background.is_some() && parity.background.is_none() {
            parity.background = Some(Element::Blank);
        }
    }
}

/// Blank a region part's three rule slots.
fn blank_region_rules(rules: &mut RegionRulesPart) {
    rules.horizontal = Some(Element::Blank);
    rules.vertical = Some(Element::Blank);
    rules.frame = Some(Element::Blank);
}

/// Blank every unstated rule slot in a `TableRulesPart`,
/// exemption-aware: a slot stated on one region exempts its whole
/// lineage (the cascade parents it resolves through), so a `blank`
/// with `body: { frame: … }` inside still boxes the body.
fn blank_rules(rules: &mut TableRulesPart) {
    use crate::plot::theme::table::RuleRegion;
    const REGIONS: &[RuleRegion] = &[
        RuleRegion::All,
        RuleRegion::Header,
        RuleRegion::Labels,
        RuleRegion::Stub,
        RuleRegion::Body,
        RuleRegion::Summary,
        RuleRegion::GrandSummary,
        RuleRegion::Footer,
        RuleRegion::RowGroup,
    ];
    fn region_part(rules: &TableRulesPart, region: RuleRegion) -> Option<&RegionRulesPart> {
        use crate::plot::theme::table::RuleRegion as R;
        match region {
            R::All => rules.all.as_ref(),
            R::Header => rules.header.as_ref(),
            R::Labels => rules.labels.as_ref(),
            R::Stub => rules.stub.as_ref(),
            R::Body => rules.body.as_ref(),
            R::Summary => rules.summary.as_ref(),
            R::GrandSummary => rules.grand_summary.as_ref(),
            R::Footer => rules.footer.as_ref(),
            R::RowGroup => rules.row_group.as_ref(),
        }
    }
    fn region_part_mut(rules: &mut TableRulesPart, region: RuleRegion) -> &mut RegionRulesPart {
        use crate::plot::theme::table::RuleRegion as R;
        match region {
            R::All => rules.all.get_or_insert_with(Default::default),
            R::Header => rules.header.get_or_insert_with(Default::default),
            R::Labels => rules.labels.get_or_insert_with(Default::default),
            R::Stub => rules.stub.get_or_insert_with(Default::default),
            R::Body => rules.body.get_or_insert_with(Default::default),
            R::Summary => rules.summary.get_or_insert_with(Default::default),
            R::GrandSummary => rules.grand_summary.get_or_insert_with(Default::default),
            R::Footer => rules.footer.get_or_insert_with(Default::default),
            R::RowGroup => rules.row_group.get_or_insert_with(Default::default),
        }
    }
    let chains: Vec<Vec<RuleRegion>> = REGIONS
        .iter()
        .map(|r| r.lineage().collect::<Vec<_>>())
        .collect();
    let chain_refs: Vec<&[RuleRegion]> = chains.iter().map(Vec::as_slice).collect();
    for slot in [RuleSlot::Horizontal, RuleSlot::Vertical, RuleSlot::Frame] {
        let stated = |r: RuleRegion| {
            region_part(rules, r).is_some_and(|p| match slot {
                RuleSlot::Horizontal => p.horizontal.is_some(),
                RuleSlot::Vertical => p.vertical.is_some(),
                RuleSlot::Frame => p.frame.is_some(),
            })
        };
        for region in layers_to_blank(&chain_refs, stated) {
            blank_region_rules_slot(region_part_mut(rules, region), slot);
        }
    }
}

/// One of a region's three rule slots.
#[derive(Clone, Copy)]
enum RuleSlot {
    Horizontal,
    Vertical,
    Frame,
}

/// Blank one rule slot of a region part.
fn blank_region_rules_slot(rules: &mut RegionRulesPart, slot: RuleSlot) {
    match slot {
        RuleSlot::Horizontal => rules.horizontal = Some(Element::Blank),
        RuleSlot::Vertical => rules.vertical = Some(Element::Blank),
        RuleSlot::Frame => rules.frame = Some(Element::Blank),
    }
}

/// Blank every element slot in the table sub-theme part, except the
/// slots the document states as exemptions.
fn blank_table(table: &mut TableThemePart) {
    for slot in [
        &mut table.title,
        &mut table.subtitle,
        &mut table.caption,
        &mut table.footnote,
    ] {
        if slot.is_none() {
            *slot = Some(Element::Blank);
        }
    }
    blank_table_cells(table);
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
    // Blank expansion runs after the sibling keys parse, so a slot
    // they state is left alone as an exemption (see `blank_table`).
    let blank_all = map.take_bool("blank")? == Some(true);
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
    if blank_all {
        blank_table(table);
    }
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
    // Blank expansion runs after the sibling keys parse (see
    // `blank_heading`).
    let blank_all = map.take_bool("blank")? == Some(true);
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
    if blank_all {
        blank_heading(heading);
    }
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
    // Blank expansion runs after the sibling keys parse (see
    // `blank_alternating`).
    let blank_all = map.take_bool("blank")? == Some(true);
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
    if blank_all {
        blank_alternating(alternating);
    }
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
    // Blank expansion runs after the sibling keys parse (see
    // `blank_rules`).
    let blank_all = map.take_bool("blank")? == Some(true);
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
    if blank_all {
        blank_rules(rules);
    }
    Ok(())
}
