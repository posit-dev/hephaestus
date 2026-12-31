//! One open document, as the render thread holds it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use hephaestus::color::Color;
use hephaestus::document::{
    read_document, write_composition, DocumentHints, ReadContext, WriteOptions,
};
use hephaestus::geometry::{Point, Rect};
use hephaestus::pick::PickIndexScene;
use hephaestus::plot::pick::{theme_channel_side, theme_path, PlotPart, PlotPath};
use hephaestus::plot::scale::AxisSide;
use hephaestus::plot::theme::{Theme, ThemePart};
use hephaestus::plot::{Plot, PlotComposition, Table, TableTextSlot};
use hephaestus::scene::recording::RecordingScene;

use crate::channel::{FrameSpec, TabId};
use crate::error::ViewerError;

/// The hit index built while drawing this document's most recent frame, and
/// what that frame was of.
///
/// Recorded separately from the frame actually shown: the frame the frontend
/// receives is drawn into the GPU renderer's own scene, which the worker
/// reuses across every open document and every frame, so nothing there
/// outlives the next `draw`. This is a second, cheap CPU-only recording of
/// the same composition at the same size purely so a later click has
/// something to query against — [`PlotComposition::render`] only re-solves
/// the layout when the size or dpi actually changed, so drawing it twice
/// costs a vector replay, not a second layout pass.
struct PickState {
    /// The recorded hit index for the frame described below.
    scene: PickIndexScene<RecordingScene>,
    /// The frame this index was built for, exactly as the frontend asked for
    /// it — device pixels and dpi before any draft halving, so a query can
    /// scale a CSS-pixel click the same way [`crate::render::Worker::draw`]
    /// scaled the request into the geometry actually recorded.
    spec: FrameSpec,
    /// [`OpenDoc::generation`] the index was built against. A reload bumps
    /// the generation without necessarily changing the frame's nominal size,
    /// so this is what tells a query the geometry underneath has moved on.
    generation: u32,
}

/// The sides a cartesian axis title can sit on, in wire order.
const TITLE_SIDES: [AxisSide; 4] = [
    AxisSide::Left,
    AxisSide::Right,
    AxisSide::Bottom,
    AxisSide::Top,
];

/// The axis side a Labels-JSON `/axis/<side>` path names.
fn wire_side(name: &str) -> AxisSide {
    match name {
        "right" => AxisSide::Right,
        "bottom" => AxisSide::Bottom,
        "top" => AxisSide::Top,
        _ => AxisSide::Left,
    }
}

/// One editable label's on-canvas home, in CSS pixels.
#[derive(serde::Serialize)]
pub struct LabelSlot {
    /// Owning scope: `None` for the document (composition chrome, legend
    /// titles), `Some` for a patch id.
    pub scope: Option<String>,
    /// The Labels-JSON path to the text — `["title"]`, `["axis","left"]`,
    /// `["legends",2,"title"]`.
    pub field: Vec<serde_json::Value>,
    /// `[x, y, width, height]` over the canvas. `None` for an empty slot,
    /// which draws nothing — it exists only in the sidebar's list.
    pub rect: Option<[f64; 4]>,
    /// The current text; `None` for an empty slot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The text with all markdown markup removed — what a UI without a
    /// renderer shows as the label's preview. `None` for an empty slot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plain: Option<String>,
    /// True for an empty slot offered so it can be created. Reachable
    /// from the sidebar's list only — nothing is drawn on the canvas.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub placeholder: bool,
}

/// The label-edit mode's slots: what the overlay draws on the canvas and
/// what the sidebar's list offers.
#[derive(serde::Serialize)]
pub struct LabelSlots {
    /// Every label currently drawn, across all scopes, plus the queried
    /// scope's empty slots (with no rect).
    pub labels: Vec<LabelSlot>,
}

/// The editable slot a pick path's label part names, if it is one:
/// `(scope, field)` with the scope routing shared by
/// [`OpenDoc::label_slots_css`] and session lookup — patch-scoped
/// labels edit the first plot of the patch, so only that plot's
/// copies of a label are offered, and a nested composition's chrome
/// edits the composition itself. `root_id` is the root composition's
/// id: its chrome is the document scope, not a composition scope.
fn slot_identity(
    path: &PlotPath,
    legend_index: &HashMap<String, usize>,
    root_id: &str,
) -> Option<(Option<String>, serde_json::Value)> {
    let part = path.part()?;
    let plot_scope = match path.plot() {
        Some((_, index)) if index != 0 => None,
        Some((id, _)) => Some(Some(id.to_string())),
        None => Some(match path.composition() {
            Some(id) if id != root_id => Some(id.to_string()),
            _ => None,
        }),
    };
    let side_name = |slot| match theme_channel_side(slot) {
        Some((0, 0)) => Some("bottom"),
        Some((0, _)) => Some("top"),
        Some((1, 0)) => Some("left"),
        Some((1, _)) => Some("right"),
        _ => None,
    };
    // Table labels belong to the table's own patch scope, like a plot's.
    // A table's free-text slots *are* the patch's title / subtitle /
    // caption; only the labels a plot has no counterpart for (footnote,
    // stub head, and the grid-addressed cells) live under `tables[0]` —
    // a patch holds at most one table, so the index is always 0.
    let table_field = |key: &str| {
        let patch = path.table()?;
        Some((
            Some(patch.to_string()),
            serde_json::json!(["tables", 0, key]),
        ))
    };
    let table_text = |key: &str| {
        let patch = path.table()?;
        Some((Some(patch.to_string()), serde_json::json!([key])))
    };
    match part {
        PlotPart::Title => Some((plot_scope?, serde_json::json!(["title"]))),
        PlotPart::Subtitle => Some((plot_scope?, serde_json::json!(["subtitle"]))),
        PlotPart::Caption => Some((plot_scope?, serde_json::json!(["caption"]))),
        PlotPart::AxisTitle => {
            let side = side_name(path.region()?)?;
            Some((plot_scope?, serde_json::json!(["axis", side])))
        }
        // Legend titles belong to the document scope, wherever the
        // legend block happens to be drawn.
        PlotPart::LegendTitle => {
            let index = *legend_index.get(path.scale()?)?;
            Some((None, serde_json::json!(["legends", index, "title"])))
        }
        PlotPart::TableTitle => table_text("title"),
        PlotPart::TableSubtitle => table_text("subtitle"),
        PlotPart::TableCaption => table_text("caption"),
        PlotPart::TableFootnote => table_field("footnote"),
        PlotPart::TableColumnLabel => {
            // The item a column-label cell carries is its grid column.
            let col = path.item()?;
            let patch = path.table()?;
            Some((
                Some(patch.to_string()),
                serde_json::json!(["tables", 0, "columns", col.to_string()]),
            ))
        }
        PlotPart::TableStubHead => table_field("stub_head"),
        PlotPart::TableSpanner => {
            // A spanner's item is the grid column it starts at.
            let col = path.item()?;
            let patch = path.table()?;
            Some((
                Some(patch.to_string()),
                serde_json::json!(["tables", 0, "spanners", col.to_string()]),
            ))
        }
        _ => None,
    }
}

/// A slot's place in the sidebar's canonical order — title, subtitle,
/// caption, axis titles (left, bottom, right, top), legend titles, then
/// table labels. A table's own fields follow the same shape: title,
/// subtitle, caption, footnote, then the grid-addressed labels (column
/// headers, spanners, stub head). The trailing keys keep a family's
/// members in their own order (legend attach order, table attach order,
/// grid column); the sort is stable.
fn slot_rank(field: &[serde_json::Value]) -> (u8, u64, u64, u64) {
    let at = |index: usize| field.get(index).and_then(|v| v.as_u64()).unwrap_or(0);
    // Column keys serialize as strings (`["tables",0,"columns","1"]`).
    let col = |index: usize| {
        field
            .get(index)
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse().ok())
            .unwrap_or(0)
    };
    match field.first().and_then(|v| v.as_str()) {
        Some("title") => (0, 0, 0, 0),
        Some("subtitle") => (1, 0, 0, 0),
        Some("caption") => (2, 0, 0, 0),
        Some("axis") => {
            let side = match field.get(1).and_then(|v| v.as_str()) {
                Some("left") => 0,
                Some("bottom") => 1,
                Some("right") => 2,
                Some("top") => 3,
                _ => 4,
            };
            (3, side, 0, 0)
        }
        Some("legends") => (4, at(1), 0, 0),
        Some("tables") => {
            let (kind, column) = match field.get(2).and_then(|v| v.as_str()) {
                Some("title") => (0, 0),
                Some("subtitle") => (1, 0),
                Some("caption") => (2, 0),
                Some("footnote") => (3, 0),
                Some("columns") => (4, col(3)),
                Some("spanners") => (5, col(3)),
                Some("stub_head") => (6, 0),
                _ => (7, 0),
            };
            (5, at(1), kind, column)
        }
        _ => (6, 0, 0, 0),
    }
}

/// The stored text of one label field — patch scopes read their own edit
/// layer first. `pointer` leads with `/`.
fn text_of(doc: &OpenDoc, scope: Option<&str>, pointer: &str) -> Option<String> {
    let labels = doc.labels_json_for(scope).ok()?;
    labels
        .pointer(pointer)
        .and_then(|v| v.as_str())
        .map(str::to_string)
}

/// Reduce a label's markdown source to its plain text: every text, code
/// and math payload with all markup dropped — formatting sigils, span
/// markers (`{.red …}` parses away rather than leaking its syntax),
/// link destinations. Link text stays; an image contributes nothing.
/// All whitespace, including breaks and block boundaries, collapses to
/// single spaces.
fn plain_text(source: &str) -> String {
    use hephaestus::text::rich::parser::{parse, RichEvent};
    let mut out = String::new();
    for event in parse(source) {
        let payload = match event {
            RichEvent::Text(s) | RichEvent::Code(s) => s,
            RichEvent::InlineMath(s) | RichEvent::DisplayMath(s) => s,
            _ => continue,
        };
        for word in payload.split_whitespace() {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(word);
        }
    }
    out
}

/// The Labels-JSON pointer of a slot's field path — `["axis","left"]` is
/// `"/axis/left"`.
fn field_pointer(field: &[serde_json::Value]) -> String {
    let joined = field
        .iter()
        .map(|part| match part {
            serde_json::Value::String(s) => s.clone(),
            other => other.to_string(),
        })
        .collect::<Vec<_>>()
        .join("/");
    format!("/{joined}")
}

/// Most segments a Labels-JSON path has — `["tables",0,"columns","3"]`
/// is the deepest the document's labels go.
const MAX_FIELD_DEPTH: usize = 8;

/// Largest array index a Labels-JSON path may carry. Far past any real
/// legend or table count; what it rules out is an index that would make
/// [`set_json_pointer`] allocate an array of that length.
const MAX_FIELD_INDEX: u64 = 4096;

/// Check a frontend-supplied Labels-JSON path's shape: non-empty, at most
/// [`MAX_FIELD_DEPTH`] segments, each an object key or a non-negative
/// integer index no larger than [`MAX_FIELD_INDEX`].
pub fn validate_label_field(field: &[serde_json::Value]) -> Result<(), ViewerError> {
    let reject = |why: &str| ViewerError::Rejected(format!("not a usable label path: {why}"));
    if field.is_empty() {
        return Err(reject("it is empty"));
    }
    if field.len() > MAX_FIELD_DEPTH {
        return Err(reject("it is too deep"));
    }
    for segment in field {
        match segment {
            serde_json::Value::String(_) => {}
            serde_json::Value::Number(n) => match n.as_u64() {
                Some(index) if index <= MAX_FIELD_INDEX => {}
                _ => return Err(reject("an index is negative, fractional or too large")),
            },
            _ => return Err(reject("a segment is neither a key nor an index")),
        }
    }
    Ok(())
}

/// Set the value at a Labels-JSON path — the inverse of
/// [`field_pointer`]: strings are object keys, numbers array indices;
/// intermediate containers are created as needed. An index may name an
/// existing element or the one just past the end, never further, so a
/// path cannot grow an array by more than the one slot it writes.
fn set_json_pointer(
    root: &mut serde_json::Value,
    field: &[serde_json::Value],
    value: serde_json::Value,
) -> Result<(), ViewerError> {
    use serde_json::Value;
    fn set(slot: &mut Value, path: &[Value], value: Value) -> Result<(), ViewerError> {
        let Some((head, rest)) = path.split_first() else {
            *slot = value;
            return Ok(());
        };
        match head {
            Value::String(key) => {
                if !slot.is_object() {
                    *slot = Value::Object(serde_json::Map::new());
                }
                let Value::Object(map) = slot else {
                    unreachable!("just ensured")
                };
                set(map.entry(key.clone()).or_insert(Value::Null), rest, value)
            }
            Value::Number(n) => {
                if !slot.is_array() {
                    *slot = Value::Array(Vec::new());
                }
                let Value::Array(arr) = slot else {
                    unreachable!("just ensured")
                };
                let index = n
                    .as_u64()
                    .and_then(|index| usize::try_from(index).ok())
                    .filter(|&index| index <= arr.len())
                    .ok_or_else(|| {
                        ViewerError::Rejected(format!("label path index {n} is out of range"))
                    })?;
                if index == arr.len() {
                    arr.push(Value::Null);
                }
                set(&mut arr[index], rest, value)
            }
            _ => Err(ViewerError::Rejected(
                "a label path segment is neither a key nor an index".into(),
            )),
        }
    }
    validate_label_field(field)?;
    set(root, field, value)
}

/// True when `scope` names a nested composition in `comp`'s scope tree
/// rather than a patch.
fn is_composition_scope(comp: &PlotComposition, scope: &str) -> bool {
    comp.scope_tree()
        .iter()
        .any(|entry| entry.kind == hephaestus::plot::ScopeKind::Composition && entry.id == scope)
}

/// The patch ids a scope's theme override installs onto: the patch
/// itself for a patch scope, every descendant patch for a nested
/// composition.
fn scope_patches(comp: &PlotComposition, scope: &str) -> Vec<String> {
    let tree = comp.scope_tree();
    let Some(position) = tree.iter().position(|entry| entry.id == scope) else {
        return Vec::new();
    };
    let entry = &tree[position];
    if entry.kind == hephaestus::plot::ScopeKind::Patch {
        return vec![scope.to_string()];
    }
    tree[position + 1..]
        .iter()
        .take_while(|e| e.depth > entry.depth)
        .filter(|e| e.kind == hephaestus::plot::ScopeKind::Patch)
        .map(|e| e.id.clone())
        .collect()
}

/// The text content of a document's labels, as the sidebar last set it.
///
/// Kept beside the composition rather than only inside it for the same
/// reason as `base_theme`: [`OpenDoc::save`] re-reads a fresh composition
/// from the document's bytes, and the edits have to be replayed onto it.
#[derive(Clone, Default)]
pub struct LabelEdits {
    pub title: Option<String>,
    pub subtitle: Option<String>,
    pub caption: Option<String>,
    /// Indexed by [`TITLE_SIDES`].
    pub axis_titles: [Option<String>; 4],
    /// One entry per composition legend, in attach order.
    pub legend_titles: Vec<Option<String>>,
    /// The scope's table labels. Populated at patch scope only: a table
    /// belongs to its patch, so the document scope carries none.
    pub table_labels: Vec<TableLabelEdits>,
}

/// One table's editable text beyond the patch scope's own free-text
/// slots: a table's title / subtitle / caption are the patch's, so what
/// remains here is the footnote, the stub head, and the grid-addressed
/// labels that parallel axis titles.
#[derive(Clone, Default)]
pub struct TableLabelEdits {
    /// The patch the table is attached to.
    pub patch: String,
    pub footnote: Option<String>,
    /// The corner cell above the stub column.
    pub stub_head: Option<String>,
    /// Column headers by grid column. Sparse: only columns carrying a
    /// label cell appear.
    pub columns: std::collections::BTreeMap<u16, Option<String>>,
    /// Spanners by the grid column each starts at.
    pub spanners: std::collections::BTreeMap<u16, Option<String>>,
}

impl TableLabelEdits {
    /// Write the edits onto `table`. Table labels live in cells rather
    /// than in optional chrome slots, so "unset" writes an empty cell
    /// rather than clearing anything.
    pub fn apply_to(&self, table: &mut Table) {
        let cells = [
            (TableTextSlot::Footnote, &self.footnote),
            (TableTextSlot::StubHead, &self.stub_head),
        ];
        for (slot, value) in cells {
            table.set_slot_text(slot, value.as_deref().unwrap_or(""));
        }
        for (col, value) in &self.columns {
            table.set_column_label(*col, value.as_deref().unwrap_or(""));
        }
        for (col, value) in &self.spanners {
            table.set_spanner(*col, value.as_deref().unwrap_or(""));
        }
    }
}

impl LabelEdits {
    /// Read the labels a document shows at document scope: the composition
    /// chrome's own values. A plot's labels are the patch scope's content
    /// and stay out of the document scope — the composition grid is the
    /// one authority on what is figure-level — and a table's labels
    /// belong to the table's patch scope likewise.
    pub fn read(comp: &PlotComposition) -> Self {
        Self {
            title: comp.title_ref().map(str::to_string),
            subtitle: comp.subtitle_ref().map(str::to_string),
            caption: comp.caption_ref().map(str::to_string),
            axis_titles: TITLE_SIDES.map(|side| comp.axis_title_ref(side).map(str::to_string)),
            legend_titles: comp
                .legend_labels()
                .into_iter()
                .map(|(_, _, title)| title.map(str::to_string))
                .collect(),
            table_labels: Vec::new(),
        }
    }

    /// Read one table's own labels — the patch scope of a table patch.
    /// The table's title / subtitle / caption cells are the scope's own
    /// free-text slots; the rest rides in the one `table_labels` row.
    pub fn read_table(table: &Table) -> Self {
        Self {
            title: table.slot_text(TableTextSlot::Title).map(str::to_string),
            subtitle: table.slot_text(TableTextSlot::Subtitle).map(str::to_string),
            caption: table.slot_text(TableTextSlot::Caption).map(str::to_string),
            table_labels: vec![TableLabelEdits {
                patch: table.patch_id().to_string(),
                footnote: table.slot_text(TableTextSlot::Footnote).map(str::to_string),
                stub_head: table.slot_text(TableTextSlot::StubHead).map(str::to_string),
                columns: table
                    .column_labels()
                    .into_iter()
                    .map(|(col, text)| (col, Some(text.to_string())))
                    .collect(),
                spanners: table
                    .spanner_labels()
                    .into_iter()
                    .map(|(col, text)| (col, Some(text.to_string())))
                    .collect(),
            }],
            ..Self::default()
        }
    }

    /// Read the chrome labels of the composition named `id` — a nested
    /// composition's scope. Legend titles stay with the document scope,
    /// and the composition's patches hold their own labels.
    pub fn read_chrome(comp: &PlotComposition, id: &str) -> Self {
        Self {
            title: comp.title_for(id).map(str::to_string),
            subtitle: comp.subtitle_for(id).map(str::to_string),
            caption: comp.caption_for(id).map(str::to_string),
            axis_titles: TITLE_SIDES.map(|side| comp.axis_title_for(id, side).map(str::to_string)),
            legend_titles: Vec::new(),
            table_labels: Vec::new(),
        }
    }

    /// Replay the edits onto the chrome of the composition named `id` —
    /// the composition scope's version of [`Self::apply_to_plot`].
    pub fn apply_to_chrome(&self, comp: &mut PlotComposition, id: &str) {
        match &self.title {
            Some(text) => comp.set_title_at(id, text),
            None => comp.clear_title_at(id),
        }
        match &self.subtitle {
            Some(text) => comp.set_subtitle_at(id, text),
            None => comp.clear_subtitle_at(id),
        }
        match &self.caption {
            Some(text) => comp.set_caption_at(id, text),
            None => comp.clear_caption_at(id),
        }
        for (side, value) in TITLE_SIDES.into_iter().zip(&self.axis_titles) {
            comp.set_axis_title_at(id, side, value.clone());
        }
    }

    /// Read one plot's own labels — the patch scope, where no chrome
    /// routing applies. Legend titles stay with the document scope, so a
    /// patch-scoped edit carries none.
    pub fn read_plot(plot: &Plot) -> Self {
        Self {
            title: plot.title_ref().map(str::to_string),
            subtitle: plot.subtitle_ref().map(str::to_string),
            caption: plot.caption_ref().map(str::to_string),
            axis_titles: TITLE_SIDES.map(|side| plot.axis_title_at(side).map(str::to_string)),
            legend_titles: Vec::new(),
            table_labels: Vec::new(),
        }
    }

    /// Replay the edits onto one plot directly — the patch scope's version
    /// of [`Self::apply_to`]. Axis titles land only where the plot has an
    /// axis on that side (`Plot::set_axis_title` no-ops otherwise), and
    /// legend titles are not routed here.
    pub fn apply_to_plot(&self, plot: &mut Plot) {
        match &self.title {
            Some(text) => plot.set_title(text),
            None => plot.clear_title(),
        }
        match &self.subtitle {
            Some(text) => plot.set_subtitle(text),
            None => plot.clear_subtitle(),
        }
        match &self.caption {
            Some(text) => plot.set_caption(text),
            None => plot.clear_caption(),
        }
        for (side, value) in TITLE_SIDES.into_iter().zip(&self.axis_titles) {
            plot.set_axis_title(side, value.clone());
        }
    }

    /// Parse the sidebar's Labels JSON. `null` or absent means unset;
    /// axis titles are addressed by side name (`left`/`right`/`bottom`/
    /// `top`), legend titles by position in the `legends` array.
    pub fn from_json(value: &serde_json::Value) -> Result<Self, ViewerError> {
        let err = || ViewerError::Rejected("not valid labels JSON".to_string());
        // A slot is null/absent (unset) or a string; anything else is
        // the frontend and the render thread disagreeing on the shape.
        let text = |slot: Option<&serde_json::Value>| -> Result<Option<String>, ViewerError> {
            match slot {
                None | Some(serde_json::Value::Null) => Ok(None),
                Some(serde_json::Value::String(s)) => Ok(Some(s.clone())),
                _ => Err(err()),
            }
        };
        let mut axis_titles: [Option<String>; 4] = Default::default();
        let axis = value.get("axis");
        for (index, side) in TITLE_SIDES.into_iter().enumerate() {
            let name = match side {
                AxisSide::Left => "left",
                AxisSide::Right => "right",
                AxisSide::Bottom => "bottom",
                AxisSide::Top => "top",
            };
            axis_titles[index] = text(axis.and_then(|a| a.get(name)))?;
        }
        let legend_titles = match value.get("legends") {
            None | Some(serde_json::Value::Null) => Vec::new(),
            Some(serde_json::Value::Array(rows)) => rows
                .iter()
                .map(|row| match row {
                    // Rows arrive as `{index, scale, title}` objects; only
                    // the title is the edit.
                    serde_json::Value::Object(_) => text(row.get("title")),
                    other => text(Some(other)),
                })
                .collect::<Result<_, ViewerError>>()?,
            _ => return Err(err()),
        };
        let table_labels = match value.get("tables") {
            None | Some(serde_json::Value::Null) => Vec::new(),
            Some(serde_json::Value::Array(rows)) => rows
                .iter()
                .map(|row| {
                    // Rows arrive as `{patch, title, …, columns}` objects;
                    // the patch names the table, the rest are the edits.
                    let Some(serde_json::Value::String(patch)) = row.get("patch") else {
                        return Err(err());
                    };
                    let col_map = |key: &str| -> Result<
                        std::collections::BTreeMap<u16, Option<String>>,
                        ViewerError,
                    > {
                        let mut out = std::collections::BTreeMap::new();
                        if let Some(cols) = row.get(key) {
                            let Some(map) = cols.as_object() else {
                                return Err(err());
                            };
                            for (col, slot) in map {
                                let Ok(col) = col.parse::<u16>() else {
                                    return Err(err());
                                };
                                out.insert(col, text(Some(slot))?);
                            }
                        }
                        Ok(out)
                    };
                    Ok(TableLabelEdits {
                        patch: patch.clone(),
                        footnote: text(row.get("footnote"))?,
                        stub_head: text(row.get("stub_head"))?,
                        columns: col_map("columns")?,
                        spanners: col_map("spanners")?,
                    })
                })
                .collect::<Result<_, ViewerError>>()?,
            _ => return Err(err()),
        };
        Ok(Self {
            title: text(value.get("title"))?,
            subtitle: text(value.get("subtitle"))?,
            caption: text(value.get("caption"))?,
            axis_titles,
            legend_titles,
            table_labels,
        })
    }

    /// Replay the edits onto `comp`. Document-scope labels are composition
    /// chrome, always: the composition grid is the one authority on where a
    /// figure-level label sits, and a single plot's own labels belong to
    /// the patch scope ([`Self::apply_to_plot`]). Deterministic on the
    /// composition's structure alone, so the on-screen composition and the
    /// fresh one a save replays onto route identically.
    pub fn apply_to(&self, comp: &mut PlotComposition) {
        match &self.title {
            Some(text) => comp.set_title(text),
            None => comp.clear_title(),
        }
        match &self.subtitle {
            Some(text) => comp.set_subtitle(text),
            None => comp.clear_subtitle(),
        }
        match &self.caption {
            Some(text) => comp.set_caption(text),
            None => comp.clear_caption(),
        }
        for (side, value) in TITLE_SIDES.into_iter().zip(&self.axis_titles) {
            comp.set_axis_title(side, value.clone());
        }
        for (index, title) in self.legend_titles.iter().enumerate() {
            comp.set_legend_title(index, title.clone());
        }
        self.apply_table_labels(comp);
    }

    /// Replay the edits onto one table — the table patch scope's version
    /// of [`Self::apply_to_plot`]: the scope's title / subtitle / caption
    /// are the table's cells, and a table has no axes. Table labels live
    /// in cells rather than in optional chrome slots, so "unset" writes
    /// an empty cell rather than clearing anything.
    pub fn apply_to_table(&self, table: &mut Table) {
        let cells = [
            (TableTextSlot::Title, &self.title),
            (TableTextSlot::Subtitle, &self.subtitle),
            (TableTextSlot::Caption, &self.caption),
        ];
        for (slot, value) in cells {
            table.set_slot_text(slot, value.as_deref().unwrap_or(""));
        }
        for row in &self.table_labels {
            row.apply_to(table);
        }
    }

    /// Replay the table rows onto `comp`, routed by each row's patch.
    /// Document-scope edits carry no table rows — a table's labels are
    /// the patch scope's content — so this is the patch scope's half of
    /// [`Self::apply_to_plot`], factored for the save replay.
    pub fn apply_table_labels(&self, comp: &mut PlotComposition) {
        for table in &self.table_labels {
            comp.update_table(&table.patch, |t| table.apply_to(t));
        }
    }
}

/// A document's base-theme state, cloned so another open document can
/// adopt it wholesale: the base, the named parts layered over it, the
/// base's provenance and its pre-edit copy.
///
/// Boxed the way `OpenDoc` boxes the same fields — a `Theme` is 46 KB by
/// value, and this crosses between documents whole.
#[derive(Clone)]
pub struct ThemeStack {
    base: Theme,
    parts: Vec<(Box<ThemePart>, String)>,
    origin: Option<crate::channel::BaseOrigin>,
    pristine: Option<Box<Theme>>,
}

/// A document, its composition, and what it takes to re-theme and re-read it.
///
/// This is the type the whole render-thread design exists for: a
/// [`PlotComposition`] memoizes shaped text behind `RefCell`/`Rc` and is
/// therefore neither `Send` nor `Sync`, so it cannot be moved to another
/// thread after it is built and cannot be reached through Tauri's managed
/// state. One thread owns every one of these for the life of the process.
pub struct OpenDoc {
    /// Identity the frontend uses for this document.
    pub id: TabId,
    /// Where it was read from. Also the watch key.
    pub path: PathBuf,
    /// The file exactly as read.
    ///
    /// Kept because rendering mutates the composition's cached solve, so an
    /// export has to start from a composition nobody has drawn — and the only
    /// way to get one is to read the document again.
    pub bytes: Vec<u8>,
    /// What is drawn.
    pub comp: PlotComposition,
    /// The size, dpi and background the writer had in mind. Advisory.
    pub hints: DocumentHints,
    /// The theme exactly as the document carried it.
    ///
    /// Never mutated, so each mode is derived from a clone. Inverting the live
    /// theme in place works once and drifts on the second identical call.
    base_theme: Theme,
    /// The theme exactly as the document was opened or last reloaded.
    /// The adjustments YAML's diff anchor while no picker base is
    /// installed: `set_base_theme` mutates `base_theme` under sidebar
    /// edits, so the pre-edit document theme would otherwise be
    /// unrecoverable. Boxed like `pristine_base`.
    opened_theme: Box<Theme>,
    /// Theme parts layered over `base_theme` in application order —
    /// later parts merge over earlier ones — each with its display
    /// name (the registry name or the file it was imported from).
    ///
    /// Applied without touching the base, which is what separates them
    /// from a sidebar edit: each layer is a named overlay the parts
    /// list can remove again, not a mutation of the document's theme.
    /// A save folds them into the written theme — a `.hep` carries one
    /// theme and has no spelling for the layered structure.
    ///
    /// Each part boxed, as is `pristine_base`: a part is 50 KB by
    /// value, and document decoding already runs close to a test
    /// thread's stack.
    theme_parts: Vec<(Box<ThemePart>, String)>,
    /// Where `base_theme` came from — a built-in, a registry theme, a
    /// brand file, a theme file — for the YAML export's `extends`.
    /// `None` while the base is the document's own.
    base_origin: Option<crate::channel::BaseOrigin>,
    /// The base exactly as installed, before any sidebar edits. The
    /// `base` argument of the two diff exports: a diff has to be taken
    /// against the theme the user started from, not the one they have
    /// since edited. Boxed — a `Theme` is 46 KB by value.
    pristine_base: Option<Box<Theme>>,
    /// The theme in place before a picker or import selection first
    /// replaced the base, so the picker's "Document theme" row can put
    /// it back. Captured on that first replacement — not at open —
    /// because sidebar edits made before then belong to what is
    /// restored. Cleared on reload, whose theme is the new document's
    /// own. Boxed like `pristine_base`.
    doc_theme: Option<Box<Theme>>,
    /// Whether the inverted theme is in use.
    pub dark: bool,
    /// Bumped on every successful reload, so a frame the frontend receives
    /// after a reload can be recognized as describing the previous document.
    pub generation: u32,
    /// The message from the most recent failed reload, if the last one failed.
    ///
    /// A failed reload keeps the previous composition on screen — the file on
    /// disk is broken, the plot the user is looking at is not — so this is
    /// what the banner says and the frame path ignores.
    pub stale: Option<String>,
    /// Version string of whatever wrote the document, when it recorded one.
    /// The thing to report when a version mismatch does happen.
    pub writer_version: Option<String>,
    /// Whether the theme or the labels have changed since the document was
    /// last opened, reloaded or saved.
    ///
    /// Tracked here rather than left for the frontend to infer, because it is
    /// this side that knows a `set_theme` actually changed anything and a
    /// `save` actually reached disk.
    pub dirty: bool,
    /// The labels as the sidebar last set them, replayed onto the
    /// on-screen composition on edit and onto a fresh one on save.
    pub labels: LabelEdits,
    /// Patch-scoped theme overrides as the sidebar last set them, by patch
    /// id. The plots inside `comp` carry the live copies; this map exists
    /// for the same reason as `labels` — [`Self::save`] re-reads the
    /// composition from `bytes`, and the edits have to be replayed onto it.
    patch_themes: HashMap<String, Option<ThemePart>>,
    /// The named theme parts layered over a patch's inherited theme,
    /// by patch id, in application order. The fold of a stack is what
    /// `patch_themes` holds; the stack survives so the parts list can
    /// remove one layer by index. A sidebar override edit retires the
    /// stack — it materializes the merged result, as it does for the
    /// document scope's layers.
    patch_parts: HashMap<String, Vec<(Box<ThemePart>, String)>>,
    /// Patch-scoped label edits, by patch id. See `patch_themes`.
    patch_labels: HashMap<String, LabelEdits>,
    /// The hit index built for the most recent frame, if one has been drawn
    /// since the document was opened, reloaded or last edited.
    ///
    /// `None` until the first frame, and after any edit —
    /// [`Self::set_base_theme`] clears it rather than leaving a query
    /// answering against geometry a new theme has already moved.
    pick: Option<PickState>,
    /// The open in-render label editing session, if any. Edits write
    /// through to the labels on every keystroke; the session only adds
    /// cursor/selection state and the retained layout on top.
    pub session: Option<super::session::LabelSession>,
}

impl OpenDoc {
    /// Read `bytes` as the document at `path` and build its composition.
    pub fn open(id: TabId, path: PathBuf, bytes: Vec<u8>, dark: bool) -> Result<Self, ViewerError> {
        let read = read_document(&bytes, ReadContext::builtin())
            .map_err(|e| ViewerError::document(&path, e))?;
        let base_theme = read.composition.theme_ref().clone();
        let labels = LabelEdits::read(&read.composition);
        let mut doc = Self {
            id,
            path,
            bytes,
            comp: read.composition,
            hints: read.hints,
            opened_theme: Box::new(base_theme.clone()),
            base_theme,
            theme_parts: Vec::new(),
            base_origin: None,
            pristine_base: None,
            doc_theme: None,
            dark,
            generation: 0,
            stale: None,
            writer_version: read.writer_version,
            dirty: false,
            labels,
            patch_themes: HashMap::new(),
            patch_parts: HashMap::new(),
            patch_labels: HashMap::new(),
            pick: None,
            session: None,
        };
        // Markdown image locations read relative to the document, not
        // the process.
        doc.comp
            .set_image_base_dir(doc.path.parent().map(std::path::Path::to_path_buf));
        doc.apply_theme();
        Ok(doc)
    }

    /// Replace the document with what is on disk at the same path.
    ///
    /// The composition is only swapped once the new bytes have decoded, so a
    /// failure leaves the previous one drawable. The caller records the
    /// failure in [`Self::stale`].
    ///
    /// An open label-editing session ends with it, silently: its working
    /// text and the text it would restore on cancel both belong to the
    /// document being replaced, and the labels they would write to are gone.
    pub fn reload(&mut self, bytes: Vec<u8>) -> Result<(), ViewerError> {
        let read = read_document(&bytes, ReadContext::builtin())
            .map_err(|e| ViewerError::document(&self.path, e))?;
        self.session = None;
        self.labels = LabelEdits::read(&read.composition);
        self.bytes = bytes;
        self.base_theme = read.composition.theme_ref().clone();
        *self.opened_theme = self.base_theme.clone();
        self.comp = read.composition;
        self.hints = read.hints;
        self.writer_version = read.writer_version;
        self.generation = self.generation.wrapping_add(1);
        self.stale = None;
        self.dirty = false;
        self.patch_themes.clear();
        self.patch_parts.clear();
        self.patch_labels.clear();
        self.theme_parts.clear();
        self.base_origin = None;
        self.pristine_base = None;
        self.doc_theme = None;
        self.pick = None;
        self.comp
            .set_image_base_dir(self.path.parent().map(std::path::Path::to_path_buf));
        self.apply_theme();
        Ok(())
    }

    /// Switch between the document's theme and its inverted form.
    ///
    /// Returns whether anything changed, so a redundant call costs no frame.
    pub fn set_dark(&mut self, dark: bool) -> bool {
        if self.dark == dark {
            return false;
        }
        self.dark = dark;
        self.apply_theme();
        true
    }

    /// The theme exactly as the document carries it — never the inverted
    /// dark-mode form.
    ///
    /// What [`crate::commands::set_theme`] reads before installing an edit,
    /// so it can carry `locale` — a part of a [`Theme`] the sidebar doesn't
    /// edit — forward into the replacement.
    pub fn base_theme(&self) -> &Theme {
        &self.base_theme
    }

    /// The document's theme as JSON, for the sidebar to render.
    ///
    /// The effective theme — the base with any applied theme part
    /// merged in — so the tree shows what is on screen. Always the
    /// un-inverted theme: dark mode is a display mode this window is
    /// in, not a fact about the document, so the sidebar shows and
    /// edits the one theme regardless of which mode is on screen.
    pub fn theme_json(&self) -> serde_json::Value {
        // Every field is a plain value with no fallible conversion in it —
        // nothing in `Theme` returns `Err` from `serde_json::Serializer`,
        // and a `Value` has no depth limit to blow.
        serde_json::to_value(self.effective_theme()).expect("Theme serializes infallibly")
    }

    /// Install `theme` as the document's base theme and re-render with it.
    ///
    /// The caller — [`crate::commands::set_theme`] — is responsible for
    /// carrying `locale` over from [`Self::base_theme`] first, since it
    /// doesn't come from the sidebar. Marks the document dirty
    /// and drops the recorded pick index, which now describes geometry the
    /// new theme has moved: the next click waits for the frame the new theme
    /// produces rather than answering against the old one.
    pub fn set_base_theme(&mut self, theme: Theme) {
        // The sidebar edits the effective theme it was shown, so an edit
        // made while parts are applied installs the merged result as the
        // new base and retires the layers — they have been folded in.
        self.base_theme = theme;
        self.theme_parts.clear();
        self.dirty = true;
        self.pick = None;
        self.apply_theme();
    }

    /// Install a whole theme from the picker or an import as the
    /// document's base, recording the provenance and pristine copy the
    /// YAML diff exports need. The adjustments made over the previous
    /// base replay onto the new one (see [`Self::replay_adjustments`]),
    /// and the applied theme parts stay: they are layers over
    /// *whatever* the base is, and swapping the base underneath them
    /// is exactly what layering is for. Marks the document dirty and
    /// drops the pick index, as [`Self::set_base_theme`] does.
    ///
    /// Fails, with nothing changed, when the adjustments cannot be carried
    /// across to the new base.
    pub fn try_install_base_theme(
        &mut self,
        theme: Theme,
        origin: crate::channel::BaseOrigin,
    ) -> Result<(), ViewerError> {
        let replayed = self.replay_adjustments(theme.clone())?;
        if self.doc_theme.is_none() {
            self.doc_theme = Some(Box::new(self.base_theme.clone()));
        }
        self.pristine_base = Some(Box::new(theme));
        self.base_origin = Some(origin);
        self.base_theme = replayed;
        self.dirty = true;
        self.pick = None;
        self.apply_theme();
        Ok(())
    }

    /// Put back the theme the document came with, kept aside by the
    /// first picker or import base. `false` when there is nothing to
    /// restore — the base is already the document's own. Adjustments
    /// made over the picker base replay onto the restored theme, as
    /// they do onto any base swap (see [`Self::replay_adjustments`]);
    /// the applied parts stay layered too. The provenance goes, since
    /// a restored document theme again has nothing to `extends`.
    ///
    /// Fails, with nothing changed, when the adjustments cannot be carried
    /// across to the restored theme.
    pub fn try_restore_doc_theme(&mut self) -> Result<bool, ViewerError> {
        let Some(theme) = self.doc_theme.as_deref() else {
            return Ok(false);
        };
        let replayed = self.replay_adjustments(theme.clone())?;
        self.doc_theme = None;
        self.base_theme = replayed;
        self.base_origin = None;
        self.pristine_base = None;
        self.dirty = true;
        self.pick = None;
        self.apply_theme();
        Ok(true)
    }

    /// The whole base-theme state, cloned for another document to
    /// adopt — Edit ▸ Apply Theme to All Documents.
    ///
    /// Everything comes along rather than just the effective theme: the
    /// layered parts stay layers (removable one at a time rather than
    /// folded in), and the provenance and pristine copy keep the themes
    /// bar's base label and the `extends` diff export working on the
    /// adopting document exactly as on the source.
    pub fn theme_stack(&self) -> ThemeStack {
        ThemeStack {
            base: self.base_theme.clone(),
            parts: self.theme_parts.clone(),
            origin: self.base_origin.clone(),
            pristine: self.pristine_base.clone(),
        }
    }

    /// Install another open document's base-theme state as this
    /// document's own — Edit ▸ Apply Theme to All Documents.
    ///
    /// The stack arrives finished, so unlike [`Self::try_install_base_theme`]
    /// nothing replays: this document's adjustments over its previous
    /// base retire rather than doubling up. `doc_theme` is deliberately
    /// untouched — it is the way back to what *this* file came with.
    /// Marks the document dirty and drops the pick index, as
    /// [`Self::set_base_theme`] does.
    pub fn adopt_theme(&mut self, stack: ThemeStack) {
        self.base_theme = stack.base;
        self.theme_parts = stack.parts;
        self.base_origin = stack.origin;
        self.pristine_base = stack.pristine;
        self.dirty = true;
        self.pick = None;
        self.apply_theme();
    }

    /// Add a theme part to the layers over the base theme and
    /// re-render. Marks the document dirty and drops the pick index,
    /// as [`Self::set_base_theme`] does.
    pub fn push_theme_part(&mut self, part: Box<ThemePart>, origin: String) {
        self.theme_parts.push((part, origin));
        self.dirty = true;
        self.pick = None;
        self.apply_theme();
    }

    /// Remove the theme part at `index` and re-render. `false` when
    /// there is no such layer — the parts list and the click that
    /// asked can disagree after a reload or a new base cleared them.
    pub fn remove_theme_part(&mut self, index: usize) -> bool {
        if index >= self.theme_parts.len() {
            return false;
        }
        self.theme_parts.remove(index);
        self.dirty = true;
        self.pick = None;
        self.apply_theme();
        true
    }

    /// The base theme's provenance and the applied parts' names, as
    /// the sidebar's themes bar displays them: `{base, parts,
    /// can_diff}`. `can_diff` gates the `extends` export mode, which
    /// needs a named base to diff against; the part mode names no base
    /// and diffs against the document's own theme, so it is always
    /// available.
    pub fn theme_info_json(&self) -> serde_json::Value {
        let parts: Vec<_> = self.theme_parts.iter().map(|entry| &entry.1).collect();
        serde_json::json!({
            "base": self.base_origin.as_ref().map(crate::channel::BaseOrigin::label),
            "parts": parts,
            "can_diff": self.base_origin.is_some(),
        })
    }

    /// The scope's provenance and applied parts for the themes bar:
    /// [`Self::theme_info_json`] for the document scope, or a patch's
    /// part stack — a patch has no base of its own (it inherits the
    /// composition's theme) and nothing to diff against.
    pub fn theme_info_json_for(
        &self,
        scope: Option<&str>,
    ) -> Result<serde_json::Value, ViewerError> {
        let Some(patch) = scope else {
            return Ok(self.theme_info_json());
        };
        self.require_scope(patch)?;
        let empty = Vec::new();
        let stack = self.patch_parts.get(patch).unwrap_or(&empty);
        let parts: Vec<_> = stack.iter().map(|entry| &entry.1).collect();
        Ok(serde_json::json!({
            "base": serde_json::Value::Null,
            "parts": parts,
            "can_diff": false,
        }))
    }

    /// Serialize the effective theme as theme YAML in `mode`, carrying
    /// `meta`'s keys. The diff mode measures against the base as
    /// installed and names it the way the loader resolves it, so it
    /// requires the base to have provenance — a document-carried theme
    /// has nothing to `extends`. The part mode names no base, so it
    /// needs none: it diffs against [`Self::adjustments_anchor`], the
    /// installed base while one carries provenance and the theme the
    /// document opened with otherwise.
    pub fn export_theme_yaml(
        &self,
        mode: crate::channel::ThemeExportMode,
        meta: &crate::channel::ThemeMeta,
    ) -> Result<String, ViewerError> {
        use crate::channel::ThemeExportMode;
        use hephaestus::plot::theme::{
            export_theme, export_theme_diff, export_theme_part_diff, with_meta, ThemeYamlMeta,
        };
        let theme = self.effective_theme();
        let yaml = match mode {
            ThemeExportMode::Standalone => export_theme(&theme),
            ThemeExportMode::Diff => {
                let (Some(origin), Some(pristine)) = (&self.base_origin, &self.pristine_base)
                else {
                    return Err(ViewerError::Rejected(
                        "no base theme to diff against — pick a base from the theme \
                         registry first"
                            .into(),
                    ));
                };
                export_theme_diff(&theme, pristine, &origin.extends())
            }
            ThemeExportMode::Part => export_theme_part_diff(&theme, self.adjustments_anchor()),
        };
        Ok(with_meta(
            &yaml,
            &ThemeYamlMeta {
                name: meta.name.clone(),
                description: meta.description.clone(),
                version: meta.version.clone(),
            },
        ))
    }

    /// The scope's adjustments layer as theme-part YAML, for the
    /// sidebar's YAML editor. At document scope the difference between
    /// the effective theme and the base it started from — the
    /// installed base while one carries provenance, the theme the
    /// document opened with otherwise — so sidebar edits and applied
    /// parts read back as the overlay they are. At a patch scope the
    /// patch's override part, verbatim. An empty layer is the
    /// `api_version` header alone — the document the editor starts
    /// from, and applying it back is a no-op.
    pub fn adjustments_yaml(&self, scope: Option<&str>) -> Result<String, ViewerError> {
        use hephaestus::plot::theme::{export_theme_part, export_theme_part_diff, API_VERSION};
        match scope {
            None => Ok(export_theme_part_diff(
                &self.effective_theme(),
                self.adjustments_anchor(),
            )),
            Some(patch) => {
                self.require_scope(patch)?;
                Ok(
                    match self.patch_themes.get(patch).and_then(Option::as_ref) {
                        Some(part) => export_theme_part(part),
                        None => format!("api_version: {API_VERSION}\n"),
                    },
                )
            }
        }
    }

    /// Parse `yaml` as a theme part and install it as the scope's
    /// adjustments layer, re-rendering with it. At document scope the
    /// part folds over the base the adjustments were diffed against
    /// and becomes the base — retiring the applied parts, as a sidebar
    /// edit does; at a patch scope it becomes the patch's override,
    /// retiring the patch's named stack likewise. A blank or
    /// comment-only document clears the layer.
    pub fn apply_adjustments_yaml(
        &mut self,
        scope: Option<&str>,
        yaml: &str,
    ) -> Result<(), crate::channel::AdjustmentsError> {
        let part = parse_adjustments_yaml(yaml)?;
        match scope {
            None => {
                let merged = self.adjustments_anchor().merge(&part);
                self.set_base_theme(merged);
                Ok(())
            }
            Some(patch) => self
                .set_patch_theme(patch, Some(part))
                .map_err(|error| crate::channel::AdjustmentsError::message(error.to_string())),
        }
    }

    /// The base the adjustments YAML diffs against and folds over: the
    /// installed base while one carries provenance, the theme the
    /// document opened with otherwise.
    fn adjustments_anchor(&self) -> &Theme {
        self.pristine_base.as_deref().unwrap_or(&self.opened_theme)
    }

    /// `base` with the current adjustments layer folded in: the
    /// difference between the effective theme and the base it is
    /// diffed against, replayed over a new base so a swap keeps what
    /// the user adjusted. The layer is computed through the same
    /// export/parse pair the YAML editor round-trips, so what
    /// survives a swap is exactly what the editor shows. An empty
    /// layer merges to nothing. The applied parts' values are in the
    /// difference too, and merge again idempotently when the parts
    /// themselves layer over the result. A layer the parser refuses is
    /// reported rather than dropped, so a swap never discards an edit
    /// silently.
    fn replay_adjustments(&self, base: Theme) -> Result<Theme, ViewerError> {
        use hephaestus::plot::theme::{export_theme_part_diff, load_theme_part};
        let yaml = export_theme_part_diff(&self.effective_theme(), self.adjustments_anchor());
        let part = load_theme_part(&yaml).map_err(|error| {
            ViewerError::Rejected(format!(
                "the current adjustments could not be carried over to the new base: {error}"
            ))
        })?;
        Ok(base.merge(&part))
    }

    /// Install `labels` as the document's label edits and re-render with
    /// them. Marks the document dirty and drops the recorded pick index,
    /// exactly as [`Self::set_base_theme`] does: an edited label re-solves
    /// the layout, which moves everything the index describes.
    pub fn set_labels(&mut self, labels: LabelEdits) {
        self.labels = labels;
        self.labels.apply_to(&mut self.comp);
        self.dirty = true;
        self.pick = None;
    }

    /// The document's labels as JSON, for the sidebar's Labels section.
    ///
    /// Legend rows carry their domain scale name so the section can say
    /// which legend a title belongs to.
    pub fn labels_json(&self) -> serde_json::Value {
        let legends: Vec<_> = self
            .comp
            .legend_labels()
            .into_iter()
            .zip(&self.labels.legend_titles)
            .map(|((index, scale, _), title)| {
                serde_json::json!({ "index": index, "scale": scale, "title": title })
            })
            .collect();
        self.labels_json_of(&self.labels, legends)
    }

    /// Serialize `edits` in the Labels-section wire shape, with `legends`
    /// as the legend rows (empty for patch scopes — legend titles belong
    /// to the document).
    fn labels_json_of(
        &self,
        edits: &LabelEdits,
        legends: Vec<serde_json::Value>,
    ) -> serde_json::Value {
        let side_name = |side: AxisSide| match side {
            AxisSide::Left => "left",
            AxisSide::Right => "right",
            AxisSide::Bottom => "bottom",
            AxisSide::Top => "top",
        };
        let axis = TITLE_SIDES
            .into_iter()
            .zip(&edits.axis_titles)
            .map(|(side, title)| (side_name(side).to_string(), serde_json::json!(title)))
            .collect::<serde_json::Map<_, _>>();
        let tables: Vec<_> = edits
            .table_labels
            .iter()
            .map(|table| {
                let col_map = |map: &std::collections::BTreeMap<u16, Option<String>>| {
                    map.iter()
                        .map(|(col, text)| (col.to_string(), serde_json::json!(text)))
                        .collect::<serde_json::Map<_, _>>()
                };
                serde_json::json!({
                    "patch": table.patch,
                    "footnote": table.footnote,
                    "stub_head": table.stub_head,
                    "columns": col_map(&table.columns),
                    "spanners": col_map(&table.spanners),
                })
            })
            .collect();
        serde_json::json!({
            "title": edits.title,
            "subtitle": edits.subtitle,
            "caption": edits.caption,
            "axis": axis,
            "legends": legends,
            "tables": tables,
        })
    }

    /// The theme JSON for a scope: the document's theme alone for the
    /// document scope, or `{document, override}` for a patch — the sidebar
    /// edits the override layer and resolves inheritance against the
    /// document. A patch with neither plots nor a table answers a null
    /// override; there is nothing to carry one until content lands there.
    pub fn theme_json_for(&self, scope: Option<&str>) -> Result<serde_json::Value, ViewerError> {
        let document = self.theme_json();
        let over = match scope {
            None => serde_json::Value::Null,
            Some(patch) => {
                self.require_scope(patch)?;
                // A nested composition carries its override on its own
                // chrome; a patch on its first plot, or on its table.
                let over = if self.is_composition_scope(patch) {
                    self.comp.theme_override_for(patch)
                } else {
                    self.comp
                        .plots_in(patch)
                        .first()
                        .and_then(Plot::theme_override_ref)
                        .or_else(|| {
                            self.comp
                                .table(patch)
                                .and_then(|table| table.theme_override_ref())
                        })
                };
                match over {
                    Some(part) => serde_json::to_value(part).expect("ThemePart serializes"),
                    None => serde_json::Value::Null,
                }
            }
        };
        Ok(serde_json::json!({ "document": document, "override": over }))
    }

    /// Layer `part` over the document theme on every plot of `patch`
    /// (`None` clears the override), and re-render. Marks the document
    /// dirty and drops the pick index, as [`Self::set_base_theme`] does.
    ///
    /// The sidebar's edit materializes the override it was shown, so
    /// any named parts the registry UI layered onto the patch are
    /// retired — folded in, as the document scope's layers are on a
    /// base edit.
    pub fn set_patch_theme(
        &mut self,
        patch: &str,
        part: Option<ThemePart>,
    ) -> Result<(), ViewerError> {
        self.patch_parts.remove(patch);
        self.install_patch_override(patch, part)
    }

    /// Add a theme part to the stack layered over `patch`'s inherited
    /// theme and re-render, as [`Self::push_theme_part`] does for the
    /// document scope. The plots' override becomes the stack's fold.
    pub fn push_patch_part(
        &mut self,
        patch: &str,
        part: Box<ThemePart>,
        name: String,
    ) -> Result<(), ViewerError> {
        self.require_scope(patch)?;
        let stack = self.patch_parts.entry(patch.to_string()).or_default();
        stack.push((part, name));
        let merged = fold_part_stack(stack);
        self.install_patch_override(patch, Some(merged))
    }

    /// Remove the part at `index` from `patch`'s stack and re-render.
    /// `false` when there is no such layer — the parts list the click
    /// came from can be stale, as [`Self::remove_theme_part`] says of
    /// the document scope. An emptied stack clears the override.
    pub fn remove_patch_part(&mut self, patch: &str, index: usize) -> Result<bool, ViewerError> {
        self.require_scope(patch)?;
        let Some(stack) = self.patch_parts.get_mut(patch) else {
            return Ok(false);
        };
        if index >= stack.len() {
            return Ok(false);
        }
        stack.remove(index);
        let merged = if stack.is_empty() {
            None
        } else {
            Some(fold_part_stack(stack))
        };
        self.install_patch_override(patch, merged)?;
        Ok(true)
    }

    /// Install `part` as the override on every plot of `patch`,
    /// recording it for [`Self::save`]'s replay.
    fn install_patch_override(
        &mut self,
        patch: &str,
        part: Option<ThemePart>,
    ) -> Result<(), ViewerError> {
        self.require_scope(patch)?;
        Self::install_scope_override(&mut self.comp, patch, &part);
        self.patch_themes.insert(patch.to_string(), part);
        self.dirty = true;
        self.pick = None;
        Ok(())
    }

    /// Install a scope's theme override on `comp`. A nested composition
    /// takes the override on its own chrome (`set_theme_override_at`)
    /// and cascades it to every plot and table inside it; a patch takes
    /// it on its plots, and on its table — a table's cells style
    /// through the override, and label editing reaches a table's
    /// markdown flags only through it.
    fn install_scope_override(comp: &mut PlotComposition, scope: &str, part: &Option<ThemePart>) {
        if is_composition_scope(comp, scope) {
            comp.set_theme_override_at(scope, part.clone());
        }
        for patch in scope_patches(comp, scope) {
            let count = comp.plots_in(&patch).len();
            for index in 0..count {
                comp.update_plot_at(&patch, index, |plot| plot.set_theme_override(part.clone()));
            }
            comp.update_table(&patch, |table| table.set_theme_override(part.clone()));
        }
    }

    /// A scope's stored label edits, or the scope's own read when nothing
    /// has been edited. A nested composition reads its chrome labels; a
    /// patch holding a table reads as the table — the table's free-text
    /// cells are the scope's title / subtitle / caption — and any plot
    /// sharing the patch has no labels of its own to offer, as the slots
    /// would collide.
    fn patch_label_edits(&self, patch: &str) -> LabelEdits {
        if let Some(edits) = self.patch_labels.get(patch) {
            return edits.clone();
        }
        if self.is_composition_scope(patch) {
            return LabelEdits::read_chrome(&self.comp, patch);
        }
        if let Some(table) = self.comp.table(patch) {
            return LabelEdits::read_table(table);
        }
        self.comp
            .plot(patch)
            .map(LabelEdits::read_plot)
            .unwrap_or_default()
    }

    /// The labels JSON for a scope: the document's chrome-vs-single-plot
    /// routing for the document scope, a patch's own labels — its first
    /// plot's and its table's — for a patch (and no legend rows: legend
    /// titles belong to the document).
    pub fn labels_json_for(&self, scope: Option<&str>) -> Result<serde_json::Value, ViewerError> {
        match scope {
            None => Ok(self.labels_json()),
            Some(patch) => {
                self.require_scope(patch)?;
                let edits = self.patch_label_edits(patch);
                Ok(self.labels_json_of(&edits, Vec::new()))
            }
        }
    }

    /// Install label edits for a scope and re-render. Patch edits land on
    /// the patch's first plot and on its table; document edits route as
    /// [`LabelEdits::apply_to`].
    pub fn set_labels_for(
        &mut self,
        scope: Option<&str>,
        labels: LabelEdits,
    ) -> Result<(), ViewerError> {
        match scope {
            None => {
                self.set_labels(labels);
            }
            Some(patch) => {
                self.require_scope(patch)?;
                Self::apply_patch_labels(&mut self.comp, patch, &labels);
                self.patch_labels.insert(patch.to_string(), labels);
                self.dirty = true;
                self.pick = None;
            }
        }
        Ok(())
    }

    /// Write a scope's edits onto the composition: onto the chrome when
    /// the scope is a nested composition, onto the table when the patch
    /// holds one (a table patch's free-text slots are the table's
    /// cells), onto the first plot otherwise.
    fn apply_patch_labels(comp: &mut PlotComposition, patch: &str, edits: &LabelEdits) {
        if is_composition_scope(comp, patch) {
            edits.apply_to_chrome(comp, patch);
        } else if comp.table(patch).is_some() {
            comp.update_table(patch, |table| edits.apply_to_table(table));
        } else {
            comp.update_plot(patch, |plot| edits.apply_to_plot(plot));
        }
    }

    /// A patch's on-canvas bounds in CSS pixels, for the sidebar's scope
    /// highlight. Answers within the same validity window as
    /// [`Self::pick_theme_at`]: the rect describes the frame on screen, so
    /// no frame yet — or one drawn before the latest edit — is `None`.
    pub fn scope_rect_css(&self, id: &str) -> Option<[f64; 4]> {
        let pick = self.pick.as_ref()?;
        if pick.generation != self.generation {
            return None;
        }
        let layout = self.comp.last_layout()?;
        // The layout keys regions by patch id, so a composition scope's
        // bounds are the union of its descendant patches'.
        let rect = if is_composition_scope(&self.comp, id) {
            scope_patches(&self.comp, id)
                .iter()
                .filter_map(|patch| layout.bounds_of(patch))
                .reduce(|acc, rect| acc.union(rect))?
        } else {
            layout.bounds_of(id)?
        };
        let scale = (pick.spec.dpi / 96.0) * if pick.spec.draft { 0.5 } else { 1.0 };
        Some([
            rect.x0 / scale,
            rect.y0 / scale,
            (rect.x1 - rect.x0) / scale,
            (rect.y1 - rect.y0) / scale,
        ])
    }

    /// Every label on canvas — the payload the label-edit mode overlays
    /// on the plot — plus the queried scope's empty slots.
    ///
    /// Existing labels are harvested from the pick index: each drawn label
    /// carries the scope chain that drew it, so a composition title and a
    /// patch title report their own scopes with no routing logic here.
    ///
    /// `scope` (`None` for the document) names whose *empty* slots to
    /// append: an empty label draws nothing, so the sidebar's list is
    /// the only handle on it.
    ///
    /// Answers within the same validity window as [`Self::pick_theme_at`].
    pub fn label_slots_css(&self, scope: Option<&str>) -> Option<LabelSlots> {
        let pick = self.pick.as_ref()?;
        if pick.generation != self.generation {
            return None;
        }
        let scale = (pick.spec.dpi / 96.0) * if pick.spec.draft { 0.5 } else { 1.0 };
        let to_css = |r: Rect| {
            [
                r.x0 / scale,
                r.y0 / scale,
                (r.x1 - r.x0) / scale,
                (r.y1 - r.y0) / scale,
            ]
        };

        let legend_index: HashMap<String, usize> = self
            .comp
            .legend_labels()
            .into_iter()
            .map(|(i, scale, _)| (scale.to_string(), i))
            .collect();

        // Walk the frame once: label parts become editable slots, unioned
        // per scope+field — one label is often several glyph runs.
        let mut order: Vec<(Option<String>, Vec<serde_json::Value>)> = Vec::new();
        let mut bounds: HashMap<(Option<String>, String), Rect> = HashMap::new();
        for (raw, rect) in pick.scene.index().scan() {
            let path = PlotPath::new(raw);
            let Some((scope, field)) = slot_identity(&path, &legend_index, self.comp.root_id())
            else {
                continue;
            };
            let key = (scope.clone(), field.to_string());
            if !bounds.contains_key(&key) {
                order.push((scope, serde_json::from_value(field).expect("array JSON")));
            }
            bounds
                .entry(key)
                .and_modify(|b| *b = b.union(rect))
                .or_insert(rect);
        }

        let mut labels: Vec<LabelSlot> = order
            .into_iter()
            .filter_map(|(scope, field)| {
                let key = serde_json::to_string(&field).expect("array JSON serializes");
                let rect = to_css(*bounds.get(&(scope.clone(), key))?);
                let pointer = field_pointer(&field);
                let text = text_of(self, scope.as_deref(), &pointer);
                Some(LabelSlot {
                    scope: scope.clone(),
                    field,
                    rect: Some(rect),
                    plain: text.as_deref().map(plain_text),
                    text,
                    placeholder: false,
                })
            })
            .collect();

        // The queried scope's *empty* slots follow, with no rect: they
        // draw nothing, so the sidebar's list is the only way to reach
        // them. Coverage matches what an edit can write: the chrome
        // labels, the four axis titles, and (document scope only —
        // legends belong to the composition) the legend titles.
        let scope_id = scope.map(str::to_string);
        let edits = match scope {
            None => self.labels.clone(),
            Some(patch) => self.patch_label_edits(patch),
        };
        let empty = |field: Vec<serde_json::Value>, filled: bool, labels: &mut Vec<LabelSlot>| {
            if !filled {
                labels.push(LabelSlot {
                    scope: scope_id.clone(),
                    field,
                    rect: None,
                    text: None,
                    plain: None,
                    placeholder: true,
                });
            }
        };
        use serde_json::json;
        // A table patch offers no empty slots: a table has no axes, and
        // a cell that doesn't exist can't be created by editing — cells
        // are the producer's grid, so only what is drawn is editable.
        let table_patch = scope.is_some_and(|patch| self.comp.table(patch).is_some());
        if !table_patch {
            empty(vec![json!("title")], edits.title.is_some(), &mut labels);
            empty(
                vec![json!("subtitle")],
                edits.subtitle.is_some(),
                &mut labels,
            );
            empty(vec![json!("caption")], edits.caption.is_some(), &mut labels);
            for (index, side) in ["left", "right", "bottom", "top"].into_iter().enumerate() {
                empty(
                    vec![json!("axis"), json!(side)],
                    edits.axis_titles[index].is_some(),
                    &mut labels,
                );
            }
        }
        if scope.is_none() {
            for index in 0..self.comp.legend_labels().len() {
                empty(
                    vec![json!("legends"), json!(index), json!("title")],
                    edits.legend_titles.get(index).is_some_and(Option::is_some),
                    &mut labels,
                );
            }
        }

        // One order whether a slot is filled or empty: the sidebar reads
        // down the chrome's own hierarchy rather than drawn labels first
        // and placeholders as a tail.
        labels.sort_by_key(|slot| slot_rank(&slot.field));

        Some(LabelSlots { labels })
    }

    /// Error when `scope` names no patch or nested composition in the
    /// composition's scope tree.
    fn require_scope(&self, scope: &str) -> Result<(), ViewerError> {
        let known = self.comp.scope_tree().iter().any(|entry| entry.id == scope);
        if known {
            Ok(())
        } else {
            Err(ViewerError::Rejected(format!("no scope named '{scope}'")))
        }
    }

    /// True when `scope` names a nested composition rather than a patch.
    fn is_composition_scope(&self, scope: &str) -> bool {
        is_composition_scope(&self.comp, scope)
    }

    /// Record the hit index built while drawing this document's most recent
    /// frame, alongside the request it answers and the generation it was
    /// drawn against. See [`Self::pick_theme_at`].
    pub fn record_pick(&mut self, scene: PickIndexScene<RecordingScene>, spec: FrameSpec) {
        self.pick = Some(PickState {
            scene,
            spec,
            generation: self.generation,
        });
    }

    /// Run one frontend event through the interactions the document
    /// declares, against the same frame index [`Self::pick_at`] queries
    /// and with the same CSS→device scaling. Answers the wasm clients'
    /// flag contract: bit 0 the frame on screen is stale, bit 1 the
    /// event engaged an interaction.
    ///
    /// A stale index is a no-op rather than an error, like a pick: the
    /// next frame's events land against a fresh one.
    pub fn interact(&mut self, event: &crate::channel::InteractEvent) -> u32 {
        let Some(pick) = self.pick.as_ref() else {
            return 0;
        };
        if pick.generation != self.generation {
            return 0;
        }
        let scale = (pick.spec.dpi / 96.0) * if pick.spec.draft { 0.5 } else { 1.0 };
        let Some(event) = translate_event(event, scale) else {
            return 0;
        };
        let outcome = self.comp.handle_event(&event, pick.scene.index());
        u32::from(outcome.needs_redraw()) | (u32::from(outcome.was_consumed()) << 1)
    }

    /// What is under `(x, y)` — CSS pixels relative to the canvas, as a
    /// pointer event on the frontend's `<canvas>` hands them over — as
    /// `(theme path, patch id)`, either half `None` when the hits there
    /// don't carry it (a mark has no theme address; the composition's own
    /// chrome belongs to no patch).
    ///
    /// `None` covers every way this can fail to answer: no frame has been
    /// drawn yet, the document has reloaded since the last one was, or
    /// nothing is under the point. All are the same non-answer to the
    /// sidebar, so none is reported as an error.
    pub fn pick_at(&self, x_css: f64, y_css: f64) -> Option<(Option<String>, Option<String>)> {
        let pick = self.pick.as_ref()?;
        if pick.generation != self.generation {
            return None;
        }
        // CSS pixels → the device pixels the frame was actually drawn at:
        // `spec.dpi` is `96 × devicePixelRatio`, and a draft frame halves
        // both the pixel dimensions and the dpi it solves at (see
        // `crate::render::frame_geometry`), so the point has to be halved the
        // same way to land in the geometry the index recorded.
        let scale = (pick.spec.dpi / 96.0) * if pick.spec.draft { 0.5 } else { 1.0 };
        let point = Point::new(x_css * scale, y_css * scale);
        let hits = pick.scene.hits_at(point);
        if hits.is_empty() {
            return None;
        }
        let theme = hits
            .iter()
            .find_map(|hit| theme_path(&PlotPath::new(hit.path)));
        let patch = hits
            .iter()
            .find_map(|hit| PlotPath::new(hit.path).plot().map(|(id, _)| id.to_string()))
            .or_else(|| {
                // A table's hits name the table's patch, not a plot's.
                hits.iter()
                    .find_map(|hit| PlotPath::new(hit.path).table().map(str::to_string))
            })
            .or_else(|| {
                // A nested composition's chrome carries no plot: the
                // scope it activates is the composition itself.
                hits.iter().find_map(|hit| {
                    PlotPath::new(hit.path)
                        .composition()
                        .filter(|id| *id != self.comp.root_id())
                        .map(str::to_string)
                })
            });
        Some((theme, patch))
    }

    // ─── In-render label editing session ─────────────────────────────
    /// Open a session on a label slot. A filled slot succeeds only when
    /// it was drawn as markdown on the last frame — the retained layout
    /// is what the cursor hit-tests against — so a plain-text slot first
    /// needs its theme element's `markdown` flag set and a frame drawn;
    /// the frontend owns that retry. An empty slot opens against an
    /// invisible stand-in that reserves its band, so the caret blinks
    /// where the label will live from the next frame on.
    pub fn begin_label_session(
        &mut self,
        scope: Option<String>,
        field: Vec<serde_json::Value>,
    ) -> bool {
        let pointer = field_pointer(&field);
        let text = text_of(self, scope.as_deref(), &pointer).unwrap_or_default();
        let empty = text.is_empty();
        self.session = Some(super::session::LabelSession::new(scope, field, text));
        self.refresh_session();
        match &self.session {
            Some(session) if session.has_layout() => true,
            // An empty slot draws nothing of its own, so an invisible
            // stand-in reserves the label's band: the layout makes room
            // before any text lands, the next frame's retained run is
            // the session's to bind, and the caret has somewhere to
            // blink.
            Some(session) if empty => {
                let (scope, field) = (session.scope.clone(), session.field.clone());
                self.session_stand_in(scope.as_deref(), &field, true);
                self.pick = None;
                true
            }
            _ => {
                self.session = None;
                false
            }
        }
    }

    /// Write (or clear) an invisible stand-in in a session's empty slot:
    /// a no-break space, which shapes with the element's line height and
    /// paints no ink. Placeholder slots are separate from the labels
    /// proper, so a save never sees the stand-in, and the slot's real
    /// text wins over it the moment typing lands.
    fn session_stand_in(&mut self, scope: Option<&str>, field: &[serde_json::Value], on: bool) {
        let text = on.then(|| "\u{A0}".to_string());
        let head = field.first().and_then(serde_json::Value::as_str);
        // A composition scope's stand-ins land on its chrome, a patch
        // scope's on the first plot's, the document's on the root chrome.
        if let Some(id) = scope.filter(|s| self.is_composition_scope(s)) {
            match head {
                Some("title") => self.comp.set_title_placeholder_at(id, text),
                Some("subtitle") => self.comp.set_subtitle_placeholder_at(id, text),
                Some("caption") => self.comp.set_caption_placeholder_at(id, text),
                Some("axis") => {
                    if let Some(side) = field.get(1).and_then(serde_json::Value::as_str) {
                        self.comp
                            .set_axis_title_placeholder_at(id, wire_side(side), text);
                    }
                }
                _ => {}
            }
            return;
        }
        match (scope, head) {
            (None, Some("title")) => self.comp.set_title_placeholder(text),
            (None, Some("subtitle")) => self.comp.set_subtitle_placeholder(text),
            (None, Some("caption")) => self.comp.set_caption_placeholder(text),
            (None, Some("axis")) => {
                if let Some(side) = field.get(1).and_then(serde_json::Value::as_str) {
                    self.comp.set_axis_title_placeholder(wire_side(side), text);
                }
            }
            (None, Some("legends")) => {
                if let Some(index) = field.get(1).and_then(serde_json::Value::as_u64) {
                    self.comp.set_legend_title_placeholder(index as usize, text);
                }
            }
            (Some(patch), Some("title")) => {
                self.comp.update_plot(patch, |plot| {
                    plot.set_title_placeholder(text);
                });
            }
            (Some(patch), Some("subtitle")) => {
                self.comp.update_plot(patch, |plot| {
                    plot.set_subtitle_placeholder(text);
                });
            }
            (Some(patch), Some("caption")) => {
                self.comp.update_plot(patch, |plot| {
                    plot.set_caption_placeholder(text);
                });
            }
            (Some(patch), Some("axis")) => {
                if let Some(side) = field.get(1).and_then(serde_json::Value::as_str) {
                    self.comp.update_plot(patch, |plot| {
                        plot.set_axis_title_placeholder(wire_side(side), text);
                    });
                }
            }
            _ => {}
        }
    }

    /// Apply one editing operation and write the result through to the
    /// document's labels — the same write the sidebar performs, so the
    /// next frame is the preview. Answers the session's state, or
    /// `None` when no session is open (or the write failed, which ends
    /// it).
    pub fn session_op(&mut self, op: super::session::LabelOp) -> Option<serde_json::Value> {
        let session = self.session.as_mut()?;
        session.apply(op);
        if let Err(error) = self.session_write_through() {
            // A dropped session ends the edit with no other sign of life.
            eprintln!("label session dropped: the write-through failed: {error}");
            self.session = None;
            return None;
        }
        let session = self.session.as_ref()?;
        serde_json::to_value(session.state()).ok()
    }

    /// Close the session. Commit keeps the written-through text (the
    /// answer carries it, for the frontend's undo bookkeeping); cancel
    /// restores the text the session opened with.
    pub fn end_label_session(&mut self, commit: bool) -> Option<String> {
        let session = self.session.take()?;
        // An emptied slot's stand-in goes with the session.
        self.session_stand_in(session.scope.as_deref(), &session.field, false);
        // Geometry moves either way, so the pick index is dropped.
        self.pick = None;
        if commit {
            Some(session.source().to_string())
        } else {
            let _ =
                self.write_label_text(session.scope.as_deref(), &session.field, session.original());
            None
        }
    }

    /// Re-acquire the session's retained layout after a frame — the
    /// geometry every cursor answer and overlay paint reads. Called
    /// from the draw path right after [`Self::record_pick`].
    pub fn refresh_session(&mut self) {
        let Self {
            session,
            pick,
            comp,
            ..
        } = self;
        let Some(session) = session.as_mut() else {
            return;
        };
        let Some(pick) = pick else { return };
        if pick.generation != self.generation {
            return;
        }
        let scale = (pick.spec.dpi / 96.0) * if pick.spec.draft { 0.5 } else { 1.0 };
        let legend_index: HashMap<String, usize> = comp
            .legend_labels()
            .into_iter()
            .map(|(i, scale, _)| (scale.to_string(), i))
            .collect();
        let want = (session.scope.clone(), session.field.clone());
        for (path, run, to_device) in pick.scene.rich_labels() {
            let path = PlotPath::new(path);
            let Some(identity) = slot_identity(&path, &legend_index, comp.root_id()) else {
                continue;
            };
            if identity.0 == want.0 && identity.1 == serde_json::Value::from(want.1.clone()) {
                session.refresh(run.clone(), to_device, scale);
                return;
            }
        }
    }

    /// What the draw path paints over the plot while a session is open:
    /// selection rectangles and the caret, in device px.
    pub fn session_overlay(&self) -> Option<(Vec<Rect>, Option<Rect>)> {
        let session = self.session.as_ref()?;
        let cursor = if session.cursor_visible() {
            session.cursor_rect_device(2.0)
        } else {
            None
        };
        Some((session.selection_rects_device(), cursor))
    }

    /// Write the session's working text into the labels.
    fn session_write_through(&mut self) -> Result<(), ViewerError> {
        let Some(session) = self.session.as_ref() else {
            return Ok(());
        };
        let (scope, field, source) = (
            session.scope.clone(),
            session.field.clone(),
            session.source().to_string(),
        );
        self.write_label_text(scope.as_deref(), &field, &source)
    }

    /// Replace one label's text — the session's write-through, shared
    /// by commit (via the per-op path) and cancel.
    fn write_label_text(
        &mut self,
        scope: Option<&str>,
        field: &[serde_json::Value],
        text: &str,
    ) -> Result<(), ViewerError> {
        let mut json = self.labels_json_for(scope)?;
        set_json_pointer(
            &mut json,
            field,
            if text.is_empty() {
                serde_json::Value::Null
            } else {
                serde_json::Value::String(text.to_string())
            },
        )?;
        let edits = LabelEdits::from_json(&json)?;
        self.set_labels_for(scope, edits)
    }

    /// Write the document's current theme back to [`Self::path`].
    ///
    /// Starts from a fresh read of [`Self::bytes`] rather than the composition
    /// on screen, for the same reason [`Self::fresh_composition`] does: a
    /// composition that has been drawn has a layout solved for one particular
    /// size cached inside it, and nothing about that belongs in a saved file.
    /// Written to a temporary file beside the target and renamed over it, so a
    /// write that fails partway — a full disk, a lost permission — leaves the
    /// previous file intact rather than a truncated one.
    pub fn save(&mut self) -> Result<(), ViewerError> {
        let read = read_document(&self.bytes, ReadContext::builtin())
            .map_err(|e| ViewerError::document(&self.path, e))?;
        let mut comp = read.composition;
        comp.set_image_base_dir(self.path.parent().map(std::path::Path::to_path_buf));
        self.carry_loaded_images(&mut comp);
        // The written theme folds the applied part in — a `.hep` carries
        // one theme and has no spelling for the layered structure.
        comp.set_theme(self.effective_theme());
        self.labels.apply_to(&mut comp);
        self.replay_patch_edits(&mut comp);

        // Embed what the composition read from locations, so a reader
        // without the files — Quick Look's sandboxed preview is one —
        // still has the pixels.
        let mut opts = WriteOptions::new().embed_images(true);
        if let Some(background) = self.hints.background {
            opts = opts.background(background);
        }
        if let Some((width, height)) = self.hints.size {
            opts = opts.size_hint(width, height);
        }
        if let Some(dpi) = self.hints.dpi {
            opts = opts.dpi_hint(dpi);
        }

        let bytes =
            write_composition(&comp, &opts).map_err(|e| ViewerError::document(&self.path, e))?;

        write_replacing(&self.path, &bytes)?;

        self.bytes = bytes;
        self.dirty = false;
        Ok(())
    }

    /// A composition nobody has drawn, for an export to render into.
    ///
    /// Re-reading rather than cloning is deliberate and is what
    /// `examples/document_load.rs` does: drawing leaves a solved layout cached
    /// against the size it was drawn at, and an export is a different size.
    pub fn fresh_composition(&self) -> Result<PlotComposition, ViewerError> {
        let read = read_document(&self.bytes, ReadContext::builtin())
            .map_err(|e| ViewerError::document(&self.path, e))?;
        let mut comp = read.composition;
        comp.set_image_base_dir(self.path.parent().map(std::path::Path::to_path_buf));
        comp.set_theme(self.theme_for(self.dark));
        self.labels.apply_to(&mut comp);
        self.replay_patch_edits(&mut comp);
        Ok(comp)
    }

    /// Re-resolve every image the on-screen composition read from a
    /// location against `comp`, so the writer's embedding pass carries
    /// them. Which locations were read is per-registry state, and a
    /// composition freshly read from `bytes` shares none of it.
    fn carry_loaded_images(&self, comp: &mut PlotComposition) {
        for name in self.comp.image_registry_ref().loaded_names() {
            comp.image_registry_mut().resolve(&name);
        }
        let mut patches: Vec<&str> = self.comp.plots().map(|(id, _)| id).collect();
        patches.sort_unstable();
        patches.dedup();
        for patch in patches {
            for (index, plot) in self.comp.plots_in(patch).iter().enumerate() {
                let names = plot.image_registry_ref().loaded_names();
                if names.is_empty() {
                    continue;
                }
                comp.update_plot_at(patch, index, |p| {
                    for name in &names {
                        p.image_registry_mut().resolve(name);
                    }
                });
            }
        }
    }

    /// Replay the session's patch-scoped theme overrides and label edits
    /// onto a freshly read composition — what [`Self::save`] and
    /// [`Self::fresh_composition`] both need, since the live copies ride
    /// inside `self.comp` and a fresh read doesn't have them.
    fn replay_patch_edits(&self, comp: &mut PlotComposition) {
        for (patch, part) in &self.patch_themes {
            Self::install_scope_override(comp, patch, part);
        }
        for (patch, edits) in &self.patch_labels {
            Self::apply_patch_labels(comp, patch, edits);
        }
    }

    /// Color a frame or an export is cleared to.
    ///
    /// Keyed to the palette's paper anchor so it inverts with the theme, which
    /// is what the background has to do — it sits outside the theme, and
    /// anything else would need its own light/dark rule. The writer's own
    /// background hint wins while its own theme is in use, since that is the
    /// color it composed the plot against; there is no inverted counterpart
    /// for it, so dark mode falls back to paper.
    ///
    /// Always opaque. A viewer shows a plot against a window, not against
    /// whatever is behind one, and an opaque clear is also what lets the
    /// renderer's unpremultiply pass take its alpha-255 fast path.
    pub fn background(&self) -> Color {
        let color = if self.dark {
            self.comp.theme_ref().palette.paper
        } else {
            self.hints
                .background
                .unwrap_or(self.comp.theme_ref().palette.paper)
        };
        color.with_alpha(1.0)
    }

    /// Re-derive the theme for the current mode and install it.
    fn apply_theme(&mut self) {
        let theme = self.theme_for(self.dark);
        self.comp.set_theme(theme);
    }

    /// The document's theme, or its inverted form.
    fn theme_for(&self, dark: bool) -> Theme {
        let theme = self.effective_theme();
        if dark {
            theme.invert()
        } else {
            theme
        }
    }

    /// The base theme with the applied theme part merged over it —
    /// what is on screen before any dark-mode inversion, and what the
    /// sidebar shows and the YAML export serializes.
    pub fn effective_theme(&self) -> Theme {
        self.theme_parts
            .iter()
            .fold(self.base_theme.clone(), |theme, entry| {
                theme.merge(&entry.0)
            })
    }

    /// Directory whose changes could be this document's.
    ///
    /// A watch is registered on the parent rather than on the file, so this is
    /// the key the watcher counts references against.
    pub fn watch_dir(&self) -> Option<&Path> {
        self.path.parent()
    }

    /// Name to show on the tab.
    pub fn title(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.path.display().to_string())
    }
}

/// Parse the sidebar's adjustments document as a theme part. A blank
/// or comment-only document is an empty part — clearing the editor
/// clears the adjustments. A syntax error carries the parser's line
/// and column over to the editor; a document that parses but doesn't
/// fit the theme vocabulary reports its key path in the message alone.
fn parse_adjustments_yaml(yaml: &str) -> Result<ThemePart, crate::channel::AdjustmentsError> {
    let blank = yaml
        .lines()
        .all(|line| line.trim().is_empty() || line.trim_start().starts_with('#'));
    if blank {
        return Ok(ThemePart::default());
    }
    hephaestus::plot::theme::load_theme_part(yaml).map_err(|error| {
        let message = error.to_string();
        let (line, column) = yaml_location(&message).unzip();
        crate::channel::AdjustmentsError {
            message,
            line,
            column,
        }
    })
}

/// The first `(line, column)` a serde_yaml error message carries, as
/// 1-based numbers — the ` at line 4 column 9` its Display appends
/// where the failure lies. Later locations in the message are context
/// ("while parsing a flow sequence at …"), not the failure.
fn yaml_location(message: &str) -> Option<(usize, usize)> {
    let at = message.find(" at line ")? + " at line ".len();
    let (line, column) = message[at..].split_once(" column ")?;
    let line = line.trim().parse().ok()?;
    let column: String = column.chars().take_while(|c| c.is_ascii_digit()).collect();
    Some((line, column.parse().ok()?))
}

/// Fold a patch's part stack into the one override part the plots
/// carry: each part layered over the fold of the ones before it.
fn fold_part_stack(stack: &[(Box<ThemePart>, String)]) -> ThemePart {
    let mut merged = (*stack[0].0).clone();
    for entry in &stack[1..] {
        merged = entry.0.merged_over(&merged);
    }
    merged
}

/// How many randomized temporary names [`create_temp_beside`] tries before
/// giving up. A collision needs a 64-bit random suffix to repeat, so a
/// second attempt is already a sign of something other than chance.
const TEMP_ATTEMPTS: usize = 8;

/// Replace the file at `path` with `bytes`, atomically.
///
/// The bytes go to a freshly created sibling first, are flushed to disk,
/// take the original file's permissions, and only then are renamed over
/// `path` — so a save that fails partway, or a crash right after one,
/// never leaves a truncated or empty file where the document was, and a
/// read-only-to-others document stays that way after a save.
pub(crate) fn write_replacing(path: &Path, bytes: &[u8]) -> Result<(), ViewerError> {
    use std::io::Write;

    let (tmp_path, mut file) = create_temp_beside(path)?;
    let written = (|| -> std::io::Result<()> {
        file.write_all(bytes)?;
        if let Ok(meta) = std::fs::metadata(path) {
            file.set_permissions(meta.permissions())?;
        }
        file.sync_all()
    })();
    drop(file);
    if let Err(error) = written {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(ViewerError::io(&tmp_path, error));
    }
    if let Err(error) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(ViewerError::io(path, error));
    }
    // The rename lives in the directory's own entry; flushing it is what
    // makes the new name survive a power loss. Best-effort — not every
    // platform can open a directory as a file.
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        if let Ok(dir) = std::fs::File::open(dir) {
            let _ = dir.sync_all();
        }
    }
    Ok(())
}

/// Create a new, empty file beside `path` under a randomized hidden name,
/// for [`write_replacing`] to fill.
///
/// `create_new` is what makes this safe in a shared directory: it refuses
/// any name that already exists — a symlink planted there included — rather
/// than following it or truncating someone else's file.
fn create_temp_beside(path: &Path) -> Result<(PathBuf, std::fs::File), ViewerError> {
    use std::hash::{BuildHasher, Hasher};

    let name = path.file_name().unwrap_or_default().to_string_lossy();
    for attempt in 0..TEMP_ATTEMPTS {
        // `RandomState` is seeded per instance from the OS, which is all the
        // randomness a temporary name needs.
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_usize(attempt);
        hasher.write_u32(std::process::id());
        let candidate = path.with_file_name(format!(".{name}.{:016x}.tmp", hasher.finish()));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(ViewerError::io(&candidate, error)),
        }
    }
    Err(ViewerError::io(
        path,
        std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "no free temporary name to save through",
        ),
    ))
}

/// A frontend event to a device-pixel [`hephaestus::event::Event`], scaled
/// by the same factor [`OpenDoc::pick_at`] applies. The DOM button index
/// and `KeyboardEvent.key` string translate here, the only place both
/// vocabularies are visible. `None` for an event the interaction layer
/// cannot use (an unnamed key).
fn translate_event(
    event: &crate::channel::InteractEvent,
    scale: f64,
) -> Option<hephaestus::event::Event> {
    use crate::channel::{DragPhaseWire, InteractEvent as Wire};
    use hephaestus::event::{
        DragPhase, Event, KeyPhase, Modifier, Modifiers, MouseButton, ScrollDelta,
    };
    let at = |x: f64, y: f64| Point::new(x * scale, y * scale);
    let button = |b: i32| match b {
        0 => MouseButton::Left,
        1 => MouseButton::Middle,
        2 => MouseButton::Right,
        other => MouseButton::Other(other as u16),
    };
    Some(match *event {
        Wire::Move { x, y } => Event::CursorMoved { position: at(x, y) },
        Wire::Leave => Event::CursorLeft,
        Wire::Down { button: b } => Event::MouseDown { button: button(b) },
        Wire::Up { button: b } => Event::MouseUp { button: button(b) },
        Wire::Drag {
            phase,
            x,
            y,
            origin_x,
            origin_y,
        } => Event::Drag {
            phase: match phase {
                DragPhaseWire::Start => DragPhase::Started,
                DragPhaseWire::Move => DragPhase::Moved,
                DragPhaseWire::End => DragPhase::Ended,
            },
            button: MouseButton::Left,
            position: at(x, y),
            origin: at(origin_x, origin_y),
        },
        Wire::DoubleClick { x, y } => Event::DoubleClick {
            button: MouseButton::Left,
            position: at(x, y),
        },
        Wire::Wheel {
            x,
            y,
            dx,
            dy,
            pixels,
        } => {
            // DOM deltas scroll down-positive; the event vocabulary is
            // scroll-up-positive. Pixel deltas scale with the frame the
            // way points do, so one wheel pixel pans one device pixel.
            let v = hephaestus::geometry::Vec2::new(-dx * scale, -dy * scale);
            Event::Scroll {
                delta: if pixels {
                    ScrollDelta::Pixels(v)
                } else {
                    ScrollDelta::Lines(v / scale)
                },
                position: at(x, y),
            }
        }
        Wire::Pinch { x, y, delta } => Event::Pinch {
            delta,
            position: at(x, y),
        },
        Wire::Key {
            down,
            ref key,
            modifiers,
            repeat,
        } => {
            let key = translate_key(key)?;
            let mut mods = Modifiers::NONE;
            mods.with(Modifier::Shift, modifiers & 1 != 0);
            mods.with(Modifier::Ctrl, modifiers & 2 != 0);
            mods.with(Modifier::Alt, modifiers & 4 != 0);
            mods.with(Modifier::Meta, modifiers & 8 != 0);
            Event::Key {
                phase: if down { KeyPhase::Down } else { KeyPhase::Up },
                key,
                modifiers: mods,
                repeat,
            }
        }
        Wire::Blur => Event::FocusLost,
    })
}

/// A `KeyboardEvent.key` string to our key, like the wasm clients'
/// `dom_key`: named keys by name, a single character as itself, and
/// nothing else.
fn translate_key(key: &str) -> Option<hephaestus::event::Key> {
    use hephaestus::event::Key;
    Some(match key {
        "ArrowLeft" => Key::ArrowLeft,
        "ArrowRight" => Key::ArrowRight,
        "ArrowUp" => Key::ArrowUp,
        "ArrowDown" => Key::ArrowDown,
        "PageUp" => Key::PageUp,
        "PageDown" => Key::PageDown,
        "Home" => Key::Home,
        "End" => Key::End,
        "Escape" => Key::Escape,
        "Enter" => Key::Enter,
        "Tab" => Key::Tab,
        " " => Key::Space,
        "Backspace" => Key::Backspace,
        "Delete" => Key::Delete,
        other => {
            let mut chars = other.chars();
            let character = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            Key::Character(character.to_ascii_lowercase())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{plain_text, set_json_pointer, validate_label_field, write_replacing};
    use serde_json::json;

    /// A fresh, empty directory for one test, removed by the caller.
    fn scratch_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "hephaestus-viewer-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Run `body` on a thread with the render thread's stack: decoding a
    /// document's theme tree recurses past a default test thread's in debug.
    fn on_big_stack(body: impl FnOnce() + Send + 'static) {
        std::thread::Builder::new()
            .stack_size(32 * 1024 * 1024)
            .spawn(body)
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn a_reload_ends_an_open_label_session() {
        on_big_stack(|| {
            use super::super::session::LabelSession;
            use super::OpenDoc;
            use crate::channel::TabId;

            const FIXTURE: &[u8] = include_bytes!("../../tests/fixtures/document.hep");
            let path = std::path::PathBuf::from("/nonexistent/document.hep");
            let mut doc = OpenDoc::open(TabId(1), path, FIXTURE.to_vec(), false).unwrap();
            doc.session = Some(LabelSession::new(
                None,
                vec![json!("title")],
                "the previous file's text".into(),
            ));

            // What Revert to Original does: re-read the bytes already held.
            let bytes = doc.bytes.clone();
            doc.reload(bytes).unwrap();

            assert!(doc.session.is_none());
            assert_eq!(doc.end_label_session(false), None, "nothing to cancel into");
        });
    }

    #[test]
    fn pointer_writes_existing_and_next_slot() {
        let mut root = json!({ "legends": [{ "title": "a" }] });
        set_json_pointer(
            &mut root,
            &[json!("legends"), json!(0), json!("title")],
            json!("b"),
        )
        .unwrap();
        set_json_pointer(
            &mut root,
            &[json!("legends"), json!(1), json!("title")],
            json!("c"),
        )
        .unwrap();
        assert_eq!(
            root,
            json!({ "legends": [{ "title": "b" }, { "title": "c" }] })
        );
    }

    #[test]
    fn pointer_refuses_an_index_past_the_end() {
        let mut root = json!({ "legends": [] });
        let field = [json!("legends"), json!(4_000_000_000u64), json!("title")];
        assert!(set_json_pointer(&mut root, &field, json!("x")).is_err());
        let field = [json!("legends"), json!(3), json!("title")];
        assert!(set_json_pointer(&mut root, &field, json!("x")).is_err());
        assert_eq!(root, json!({ "legends": [] }));
    }

    #[test]
    fn label_fields_are_shape_checked() {
        assert!(validate_label_field(&[json!("title")]).is_ok());
        assert!(
            validate_label_field(&[json!("tables"), json!(0), json!("columns"), json!("3")])
                .is_ok()
        );
        assert!(validate_label_field(&[]).is_err());
        assert!(validate_label_field(&[json!("legends"), json!(-1)]).is_err());
        assert!(validate_label_field(&[json!("legends"), json!(1.5)]).is_err());
        assert!(validate_label_field(&[json!("legends"), json!(1e12)]).is_err());
        assert!(validate_label_field(&[json!(null)]).is_err());
        assert!(validate_label_field(&vec![json!("a"); 9]).is_err());
    }

    #[test]
    fn replacing_write_leaves_no_temp_and_skips_a_planted_name() {
        let dir = scratch_dir("save");
        let target = dir.join("plot.hep");
        std::fs::write(&target, b"old").unwrap();
        // A file at the name a fixed-suffix writer would use is never touched.
        let planted = dir.join("plot.hep.tmp");
        std::fs::write(&planted, b"someone else's").unwrap();

        write_replacing(&target, b"new").unwrap();

        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        assert_eq!(std::fs::read(&planted).unwrap(), b"someone else's");
        let mut names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        assert_eq!(names, ["plot.hep", "plot.hep.tmp"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn replacing_write_keeps_the_original_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch_dir("perms");
        let target = dir.join("plot.hep");
        std::fs::write(&target, b"old").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640)).unwrap();

        write_replacing(&target, b"new").unwrap();

        let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn plain_source_passes_through() {
        assert_eq!(plain_text("hello world"), "hello world");
    }

    #[test]
    fn span_markers_vanish() {
        assert_eq!(plain_text("{.red warning} ahead"), "warning ahead");
        assert_eq!(plain_text("{#c0392b red} x"), "red x");
    }

    #[test]
    fn formatting_sigils_vanish() {
        assert_eq!(plain_text("a **bold** and *em* move"), "a bold and em move");
        assert_eq!(plain_text("run `cargo test` now"), "run cargo test now");
    }

    #[test]
    fn link_keeps_text_drops_url() {
        assert_eq!(
            plain_text("see [the docs](https://example.com) here"),
            "see the docs here"
        );
    }

    #[test]
    fn image_contributes_nothing() {
        assert_eq!(plain_text("a ![plot](fig.png) b"), "a b");
    }

    #[test]
    fn blocks_collapse_to_one_line() {
        assert_eq!(
            plain_text("# Title\n\nfirst\n\nsecond"),
            "Title first second"
        );
        assert_eq!(plain_text("- one\n- two"), "one two");
    }
}
