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
use hephaestus::plot::{Plot, PlotComposition, TableTextSlot};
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

/// One editable label's on-canvas home, in CSS pixels.
#[derive(serde::Serialize)]
pub struct LabelSlot {
    /// Owning scope: `None` for the document (composition chrome, legend
    /// titles), `Some` for a patch id.
    pub scope: Option<String>,
    /// The Labels-JSON path to the text — `["title"]`, `["axis","left"]`,
    /// `["legends",2,"title"]`.
    pub field: Vec<serde_json::Value>,
    /// `[x, y, width, height]` over the canvas.
    pub rect: [f64; 4],
    /// The current text. Placeholders carry their sentinel.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// True when the text is an injected placeholder sentinel rather than
    /// document content — the overlay styles it as an affordance.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub placeholder: bool,
}

/// What the label-edit mode overlays on the canvas.
#[derive(serde::Serialize)]
pub struct LabelSlots {
    /// Every label currently drawn, across all scopes — including the
    /// active scope's injected placeholders.
    pub labels: Vec<LabelSlot>,
}

/// The stand-in text an injected placeholder carries, by Labels-JSON
/// pointer. Real layout needs real words: a sentinel shapes like the label
/// it stands in for.
fn sentinel_for(pointer: &str) -> &'static str {
    match pointer {
        "/title" => "Title",
        "/subtitle" => "Subtitle",
        "/caption" => "Caption",
        p if p.starts_with("/axis/") => "Axis title",
        _ => "Legend title",
    }
}

/// The stored text of one label field — patch scopes read their own edit
/// layer first. `pointer` leads with `/`.
/// The editable slot a pick path's label part names, if it is one:
/// `(scope, field)` with the patch-scope routing shared by
/// [`OpenDoc::label_slots_css`] and session lookup — patch-scoped
/// labels edit the first plot of the patch, so only that plot's
/// copies of a label are offered.
fn slot_identity(
    path: &PlotPath,
    legend_index: &HashMap<String, usize>,
    table_index: &HashMap<String, usize>,
) -> Option<(Option<String>, serde_json::Value)> {
    let part = path.part()?;
    let plot_scope = match path.plot() {
        Some((_, index)) if index != 0 => None,
        Some((id, _)) => Some(Some(id.to_string())),
        None => Some(None),
    };
    let side_name = |slot| match theme_channel_side(slot) {
        Some((0, 0)) => Some("bottom"),
        Some((0, _)) => Some("top"),
        Some((1, 0)) => Some("left"),
        Some((1, _)) => Some("right"),
        _ => None,
    };
    // Table labels belong to the document scope, wherever the table is
    // drawn — like legend titles, addressed by attach order.
    let table_field = |key: &str| {
        let index = *table_index.get(path.table()?)?;
        Some((None, serde_json::json!(["tables", index, key])))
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
        PlotPart::TableTitle => table_field("title"),
        PlotPart::TableSubtitle => table_field("subtitle"),
        PlotPart::TableCaption => table_field("caption"),
        PlotPart::TableFootnote => table_field("footnote"),
        PlotPart::TableColumnLabel => {
            let index = *table_index.get(path.table()?)?;
            // The item a column-label cell carries is its grid column.
            let col = path.item()?;
            Some((
                None,
                serde_json::json!(["tables", index, "columns", col.to_string()]),
            ))
        }
        PlotPart::TableStubHead => table_field("stub_head"),
        PlotPart::TableSpanner => {
            let index = *table_index.get(path.table()?)?;
            // A spanner's item is the grid column it starts at.
            let col = path.item()?;
            Some((
                None,
                serde_json::json!(["tables", index, "spanners", col.to_string()]),
            ))
        }
        _ => None,
    }
}

fn text_of(doc: &OpenDoc, scope: Option<&str>, pointer: &str) -> Option<String> {
    let labels = doc.labels_json_for(scope).ok()?;
    labels
        .pointer(pointer)
        .and_then(|v| v.as_str())
        .map(str::to_string)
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

/// Set the value at a Labels-JSON path — the inverse of
/// [`field_pointer`]: strings are object keys, numbers array indices;
/// intermediate containers are created as needed.
fn set_json_pointer(
    root: &mut serde_json::Value,
    field: &[serde_json::Value],
    value: serde_json::Value,
) {
    use serde_json::Value;
    fn set(slot: &mut Value, path: &[Value], value: Value) {
        match path {
            [] => *slot = value,
            [head, rest @ ..] => match head {
                Value::String(key) => {
                    if !slot.is_object() {
                        *slot = Value::Object(serde_json::Map::new());
                    }
                    set(
                        slot.as_object_mut()
                            .expect("just ensured")
                            .entry(key.clone())
                            .or_insert(Value::Null),
                        rest,
                        value,
                    );
                }
                Value::Number(n) => {
                    let index = n.as_u64().unwrap_or(0) as usize;
                    if !slot.is_array() {
                        *slot = Value::Array(Vec::new());
                    }
                    let arr = slot.as_array_mut().expect("just ensured");
                    if arr.len() <= index {
                        arr.resize(index + 1, Value::Null);
                    }
                    set(&mut arr[index], rest, value);
                }
                _ => {}
            },
        }
    }
    set(root, field, value);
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
    /// One entry per composition table, in attach order. Like legend
    /// titles, table labels belong to the document scope wherever the
    /// table is drawn.
    pub table_labels: Vec<TableLabelEdits>,
}

/// One table's editable text: the free-text slots a plot's title /
/// subtitle / caption parallel, plus the column headers that parallel
/// axis titles.
#[derive(Clone, Default)]
pub struct TableLabelEdits {
    /// The patch the table is attached to.
    pub patch: String,
    pub title: Option<String>,
    pub subtitle: Option<String>,
    pub caption: Option<String>,
    pub footnote: Option<String>,
    /// The corner cell above the stub column.
    pub stub_head: Option<String>,
    /// Column headers by grid column. Sparse: only columns carrying a
    /// label cell appear.
    pub columns: std::collections::BTreeMap<u16, Option<String>>,
    /// Spanners by the grid column each starts at.
    pub spanners: std::collections::BTreeMap<u16, Option<String>>,
}

impl LabelEdits {
    /// Read the labels a document shows at document scope: the composition
    /// chrome's own values. A plot's labels are the patch scope's content
    /// and stay out of the document scope — the composition grid is the
    /// one authority on what is figure-level.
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
            table_labels: comp
                .tables()
                .map(|(patch, table)| TableLabelEdits {
                    patch: patch.to_string(),
                    title: table.slot_text(TableTextSlot::Title).map(str::to_string),
                    subtitle: table.slot_text(TableTextSlot::Subtitle).map(str::to_string),
                    caption: table.slot_text(TableTextSlot::Caption).map(str::to_string),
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
                })
                .collect(),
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
                        title: text(row.get("title"))?,
                        subtitle: text(row.get("subtitle"))?,
                        caption: text(row.get("caption"))?,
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
        for table in &self.table_labels {
            comp.update_table(&table.patch, |t| {
                // Table labels live in cells rather than in optional
                // chrome slots, so "unset" writes an empty cell rather
                // than clearing anything.
                let cells = [
                    (TableTextSlot::Title, &table.title),
                    (TableTextSlot::Subtitle, &table.subtitle),
                    (TableTextSlot::Caption, &table.caption),
                    (TableTextSlot::Footnote, &table.footnote),
                    (TableTextSlot::StubHead, &table.stub_head),
                ];
                for (slot, value) in cells {
                    t.set_slot_text(slot, value.as_deref().unwrap_or(""));
                }
                for (col, value) in &table.columns {
                    t.set_column_label(*col, value.as_deref().unwrap_or(""));
                }
                for (col, value) in &table.spanners {
                    t.set_spanner(*col, value.as_deref().unwrap_or(""));
                }
            });
        }
    }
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
    /// Patch-scoped label edits, by patch id. See `patch_themes`.
    patch_labels: HashMap<String, LabelEdits>,
    /// The hit index built for the most recent frame, if one has been drawn
    /// since the document was opened, reloaded or last edited.
    ///
    /// `None` until the first frame, and after any edit —
    /// [`Self::set_base_theme`] clears it rather than leaving a query
    /// answering against geometry a new theme has already moved.
    pick: Option<PickState>,
    /// Label-edit mode's placeholder scope: `Some(None)` is the document
    /// scope, `Some(Some(id))` a patch, `None` off. While set, the scope's
    /// unset label slots carry placeholder stand-ins on the composition —
    /// drawn greyed, italic and underlined by hephaestus itself — so an
    /// empty label gets real layout, styling and pick geometry, and the
    /// user clicks the placeholder exactly where the label will live.
    /// Placeholder slots are separate from the labels proper: they can
    /// never leak into [`Self::save`].
    placeholder_scope: Option<Option<String>>,
    /// Labels-JSON pointers of the slots currently holding placeholder
    /// stand-ins — what [`Self::label_slots_css`] flags as placeholders.
    /// Which scope each pointer was injected for — the document scope's
    /// stand-in and a patch's own label share pointers like `/title`, so
    /// the scope is part of the identity.
    injected: Vec<(Option<String>, String)>,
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
            base_theme,
            dark,
            generation: 0,
            stale: None,
            writer_version: read.writer_version,
            dirty: false,
            labels,
            patch_themes: HashMap::new(),
            patch_labels: HashMap::new(),
            pick: None,
            placeholder_scope: None,
            injected: Vec::new(),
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
    pub fn reload(&mut self, bytes: Vec<u8>) -> Result<(), ViewerError> {
        let read = read_document(&bytes, ReadContext::builtin())
            .map_err(|e| ViewerError::document(&self.path, e))?;
        self.labels = LabelEdits::read(&read.composition);
        self.bytes = bytes;
        self.base_theme = read.composition.theme_ref().clone();
        self.comp = read.composition;
        self.hints = read.hints;
        self.writer_version = read.writer_version;
        self.generation = self.generation.wrapping_add(1);
        self.stale = None;
        self.dirty = false;
        self.patch_themes.clear();
        self.patch_labels.clear();
        self.pick = None;
        self.comp
            .set_image_base_dir(self.path.parent().map(std::path::Path::to_path_buf));
        self.apply_theme();
        // A reloaded composition holds none of the injected sentinels.
        self.injected.clear();
        self.inject_placeholders();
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
    /// Always the un-inverted theme: dark mode is a display mode this window
    /// is in, not a fact about the document, so the sidebar shows and edits
    /// the one theme regardless of which mode is on screen.
    pub fn theme_json(&self) -> serde_json::Value {
        // Every field is a plain value with no fallible conversion in it —
        // nothing in `Theme` returns `Err` from `serde_json::Serializer`,
        // and a `Value` has no depth limit to blow.
        serde_json::to_value(&self.base_theme).expect("Theme serializes infallibly")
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
        self.base_theme = theme;
        self.dirty = true;
        self.pick = None;
        self.apply_theme();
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
                    "title": table.title,
                    "subtitle": table.subtitle,
                    "caption": table.caption,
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
    /// document. A patch without plots answers a null override; there is
    /// nothing to carry one until a plot lands there.
    pub fn theme_json_for(&self, scope: Option<&str>) -> Result<serde_json::Value, ViewerError> {
        let document = self.theme_json();
        let over = match scope {
            None => serde_json::Value::Null,
            Some(patch) => {
                self.require_patch(patch)?;
                match self
                    .comp
                    .plots_in(patch)
                    .first()
                    .and_then(Plot::theme_override_ref)
                {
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
    pub fn set_patch_theme(
        &mut self,
        patch: &str,
        part: Option<ThemePart>,
    ) -> Result<(), ViewerError> {
        self.require_patch(patch)?;
        let count = self.comp.plots_in(patch).len();
        for index in 0..count {
            self.comp
                .update_plot_at(patch, index, |plot| plot.set_theme_override(part.clone()));
        }
        self.patch_themes.insert(patch.to_string(), part);
        self.dirty = true;
        self.pick = None;
        Ok(())
    }

    /// The labels JSON for a scope: the document's chrome-vs-single-plot
    /// routing for the document scope, a patch's first plot's own labels
    /// (and no legend rows) for a patch.
    pub fn labels_json_for(&self, scope: Option<&str>) -> Result<serde_json::Value, ViewerError> {
        match scope {
            None => Ok(self.labels_json()),
            Some(patch) => {
                self.require_patch(patch)?;
                let edits = self
                    .patch_labels
                    .get(patch)
                    .cloned()
                    .or_else(|| self.comp.plot(patch).map(LabelEdits::read_plot))
                    .unwrap_or_default();
                Ok(self.labels_json_of(&edits, Vec::new()))
            }
        }
    }

    /// Install label edits for a scope and re-render. Patch edits land on
    /// the patch's first plot; document edits route as [`LabelEdits::apply_to`].
    pub fn set_labels_for(
        &mut self,
        scope: Option<&str>,
        labels: LabelEdits,
    ) -> Result<(), ViewerError> {
        // Recompute the placeholders around the edit: a slot the edit
        // fills keeps no stand-in, and its `injected` entry goes stale.
        self.clear_placeholders();
        match scope {
            None => {
                self.set_labels(labels);
            }
            Some(patch) => {
                self.require_patch(patch)?;
                self.comp
                    .update_plot(patch, |plot| labels.apply_to_plot(plot));
                self.patch_labels.insert(patch.to_string(), labels);
                self.dirty = true;
                self.pick = None;
            }
        }
        // Slots the edit emptied earn their placeholders back.
        self.inject_placeholders();
        Ok(())
    }

    /// Enter, move or leave label-edit mode. `Some(None)` injects the
    /// document scope's placeholders, `Some(Some(id))` a patch's, `None`
    /// strips them back out. Either way the stand-ins change what the
    /// composition draws, so the recorded frame's geometry is invalidated.
    pub fn set_label_placeholders(&mut self, scope: Option<Option<String>>) {
        self.clear_placeholders();
        self.placeholder_scope = scope;
        self.inject_placeholders();
        self.pick = None;
    }

    /// Strip every placeholder stand-in back out. Placeholders live in
    /// their own slots on the composition, so clearing never touches a
    /// real label — every slot of the active scope can simply be zeroed.
    fn clear_placeholders(&mut self) {
        if self.injected.is_empty() {
            return;
        }
        self.injected.clear();
        fn clear_plot(plot: &mut hephaestus::plot::Plot) {
            plot.set_title_placeholder(None);
            plot.set_subtitle_placeholder(None);
            plot.set_caption_placeholder(None);
            for side in TITLE_SIDES {
                plot.set_axis_title_placeholder(side, None);
            }
        }
        match self.placeholder_scope.clone().flatten() {
            None => {
                self.comp.set_title_placeholder(None);
                self.comp.set_subtitle_placeholder(None);
                self.comp.set_caption_placeholder(None);
                for side in TITLE_SIDES {
                    self.comp.set_axis_title_placeholder(side, None);
                }
                for index in 0..self.comp.legend_labels().len() {
                    self.comp.set_legend_title_placeholder(index, None);
                }
            }
            Some(patch) => self.comp.update_plot(&patch, clear_plot),
        }
    }

    /// Fill the placeholder scope's unset label slots with stand-in text.
    /// Document-scope stand-ins always land on the composition chrome's own
    /// slots — the composition grid is the one authority on where a
    /// figure-level label sits — while patch-scope stand-ins land on the
    /// patch's plot, where [`LabelEdits::apply_to_plot`] routes its edits.
    /// The fill writes the composition's placeholder slots, so no real
    /// label string is ever borrowed for a stand-in.
    fn inject_placeholders(&mut self) {
        let Some(scope) = self.placeholder_scope.clone() else {
            return;
        };
        let edits = match &scope {
            None => self.labels.clone(),
            Some(patch) => self
                .patch_labels
                .get(patch)
                .cloned()
                .or_else(|| self.comp.plot(patch).map(LabelEdits::read_plot))
                .unwrap_or_default(),
        };
        // The slot an editing session is open on gets an invisible
        // stand-in: painting real words would show text the session
        // doesn't hold, but leaving the slot empty would collapse the
        // space the layout reserves for the label. A no-break space
        // shapes with line height and paints no ink.
        let session_slot = self
            .session
            .as_ref()
            .map(|s| (s.scope.clone(), field_pointer(&s.field)));
        let mut injected: Vec<(Option<String>, String)> = Vec::new();
        let mut text_for = |pointer: &str, filled: bool| -> Option<String> {
            if filled {
                return None;
            }
            let held = session_slot
                .as_ref()
                .is_some_and(|(s, p)| *s == scope && p.as_str() == pointer);
            injected.push((scope.clone(), pointer.to_string()));
            Some(if held {
                "\u{A0}".to_string()
            } else {
                sentinel_for(pointer).to_string()
            })
        };

        let title = text_for("/title", edits.title.is_some());
        let subtitle = text_for("/subtitle", edits.subtitle.is_some());
        let caption = text_for("/caption", edits.caption.is_some());
        let axis: [Option<String>; 4] = {
            let mut out: [Option<String>; 4] = Default::default();
            for (i, side) in ["left", "right", "bottom", "top"].into_iter().enumerate() {
                out[i] = text_for(&format!("/axis/{side}"), edits.axis_titles[i].is_some());
            }
            out
        };
        let legends: Vec<Option<String>> = if scope.is_none() {
            edits
                .legend_titles
                .iter()
                .enumerate()
                .map(|(index, slot)| text_for(&format!("/legends/{index}/title"), slot.is_some()))
                .collect()
        } else {
            Vec::new()
        };
        self.injected = injected;

        // Document-scope stand-ins always land on the composition chrome's
        // own slots: the composition grid is the one authority on where a
        // figure-level label sits, and it stays put as patches come and go.
        // Patch-scope stand-ins are the patch's plot's own labels.
        match &scope {
            None => {
                for (value, chrome_set) in [
                    (
                        title,
                        PlotComposition::set_title_placeholder
                            as fn(&mut PlotComposition, Option<String>),
                    ),
                    (subtitle, PlotComposition::set_subtitle_placeholder),
                    (caption, PlotComposition::set_caption_placeholder),
                ] {
                    if value.is_some() {
                        chrome_set(&mut self.comp, value);
                    }
                }
                for (side, value) in TITLE_SIDES.into_iter().zip(axis) {
                    if value.is_some() {
                        self.comp.set_axis_title_placeholder(side, value);
                    }
                }
                for (index, text) in legends.into_iter().enumerate() {
                    if text.is_some() {
                        self.comp.set_legend_title_placeholder(index, text);
                    }
                }
            }
            Some(patch) => self.comp.update_plot(patch, |plot| {
                if let Some(text) = title {
                    plot.set_title_placeholder(Some(text));
                }
                if let Some(text) = subtitle {
                    plot.set_subtitle_placeholder(Some(text));
                }
                if let Some(text) = caption {
                    plot.set_caption_placeholder(Some(text));
                }
                for (side, text) in TITLE_SIDES.into_iter().zip(axis) {
                    if text.is_some() {
                        plot.set_axis_title_placeholder(side, text);
                    }
                }
            }),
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
        let rect = self.comp.last_layout()?.bounds_of(id)?;
        let scale = (pick.spec.dpi / 96.0) * if pick.spec.draft { 0.5 } else { 1.0 };
        Some([
            rect.x0 / scale,
            rect.y0 / scale,
            (rect.x1 - rect.x0) / scale,
            (rect.y1 - rect.y0) / scale,
        ])
    }

    /// Every label on canvas, plus where the active scope's unset labels
    /// would go — the payload the label-edit mode overlays on the plot.
    ///
    /// Existing labels are harvested from the pick index: each drawn label
    /// carries the scope chain that drew it, so a composition title and a
    /// patch title report their own scopes with no routing logic here.
    /// Injected placeholders are drawn labels like any other — the
    /// `placeholder` flag is what tells them apart, matched on the
    /// injection bookkeeping rather than on where they landed.
    ///
    /// Answers within the same validity window as [`Self::pick_theme_at`].
    pub fn label_slots_css(&self) -> Option<LabelSlots> {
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
        let table_index: HashMap<String, usize> = self
            .comp
            .tables()
            .enumerate()
            .map(|(i, (id, _))| (id.to_string(), i))
            .collect();

        // Walk the frame once: label parts become editable slots, unioned
        // per scope+field — one label is often several glyph runs.
        let mut order: Vec<(Option<String>, Vec<serde_json::Value>)> = Vec::new();
        let mut bounds: HashMap<(Option<String>, String), Rect> = HashMap::new();
        for (raw, rect) in pick.scene.index().scan() {
            let path = PlotPath::new(raw);
            let Some((scope, field)) = slot_identity(&path, &legend_index, &table_index) else {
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

        let labels = order
            .into_iter()
            .filter_map(|(scope, field)| {
                let key = serde_json::to_string(&field).expect("array JSON serializes");
                let rect = to_css(*bounds.get(&(scope.clone(), key))?);
                let pointer = field_pointer(&field);
                // A placeholder is a slot we injected into this scope. The
                // scope is part of the match — a patch's real title and the
                // document's injected one share the `/title` pointer.
                let placeholder = self
                    .injected
                    .iter()
                    .any(|(s, p)| *p == pointer && *s == scope);
                let text = if placeholder {
                    Some(sentinel_for(&pointer).to_string())
                } else {
                    text_of(self, scope.as_deref(), &pointer)
                };
                Some(LabelSlot {
                    scope,
                    field,
                    rect,
                    text,
                    placeholder,
                })
            })
            .collect();

        Some(LabelSlots { labels })
    }

    /// Error when `patch` names no patch in the composition's scope tree.
    fn require_patch(&self, patch: &str) -> Result<(), ViewerError> {
        let known = self
            .comp
            .scope_tree()
            .iter()
            .any(|entry| entry.kind == hephaestus::plot::ScopeKind::Patch && entry.id == patch);
        if known {
            Ok(())
        } else {
            Err(ViewerError::Rejected(format!("no patch named '{patch}'")))
        }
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

    /// The theme-tree path of whatever is under `(x, y)`, in CSS pixels
    /// relative to the canvas — what a pointer event on the frontend's
    /// `<canvas>` hands over.
    ///
    /// `None` covers every way this can fail to answer: no frame has been
    /// drawn yet, the document has reloaded since the last one was, nothing
    /// is under the point, or what is under it has no theme address (a
    /// graticule, a mark — styled by data, not by chrome). All four are the
    /// same non-answer to the sidebar, so none is reported as an error.
    /// What is under `(x, y)`, as `(theme path, patch id)` — either half
    /// `None` when the hits there don't carry it (a mark has no theme
    /// address; the composition's own chrome belongs to no patch).
    ///
    /// `None` covers every way this can fail to answer: no frame has been
    /// drawn yet, the document has reloaded since the last one was, or
    /// nothing is under the point.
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
            .find_map(|hit| PlotPath::new(hit.path).plot().map(|(id, _)| id.to_string()));
        Some((theme, patch))
    }

    // ─── In-render label editing session ─────────────────────────────

    /// Open a session on a label slot. Succeeds only when the slot was
    /// drawn as markdown on the last frame — the retained layout is
    /// what the cursor hit-tests against — so a plain-text slot first
    /// needs its theme element's `markdown` flag set and a frame drawn;
    /// the frontend owns that retry.
    pub fn begin_label_session(
        &mut self,
        scope: Option<String>,
        field: Vec<serde_json::Value>,
    ) -> bool {
        let pointer = field_pointer(&field);
        // A placeholder slot's sentinel is layout stand-in, not content:
        // the session opens empty — typing fills the slot — and cancel
        // restores the empty slot, which re-earns its sentinel once the
        // session ends.
        let is_placeholder = self
            .injected
            .iter()
            .any(|(s, p)| *s == scope && *p == pointer);
        let text = if is_placeholder {
            String::new()
        } else {
            text_of(self, scope.as_deref(), &pointer).unwrap_or_default()
        };
        self.session = Some(super::session::LabelSession::new(scope, field, text));
        self.refresh_session();
        match &self.session {
            Some(session) if session.has_layout() => true,
            _ => {
                self.session = None;
                false
            }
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
        if self.session_write_through().is_err() {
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
        // The session's slot was withheld from placeholder injection; an
        // emptied slot earns its sentinel back now the session is gone.
        // Geometry moves either way, so the pick index is dropped.
        self.clear_placeholders();
        self.inject_placeholders();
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
        let table_index: HashMap<String, usize> = comp
            .tables()
            .enumerate()
            .map(|(i, (id, _))| (id.to_string(), i))
            .collect();
        let want = (session.scope.clone(), session.field.clone());
        for (path, run, to_device) in pick.scene.rich_labels() {
            let path = PlotPath::new(path);
            let Some(identity) = slot_identity(&path, &legend_index, &table_index) else {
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
        );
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
        comp.set_theme(self.base_theme.clone());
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

        let tmp_path = temp_path_for(&self.path);
        std::fs::write(&tmp_path, &bytes).map_err(|e| ViewerError::io(&tmp_path, e))?;
        if let Err(error) = std::fs::rename(&tmp_path, &self.path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(ViewerError::io(&self.path, error));
        }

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
            for index in 0..comp.plots_in(patch).len() {
                comp.update_plot_at(patch, index, |plot| plot.set_theme_override(part.clone()));
            }
        }
        for (patch, edits) in &self.patch_labels {
            comp.update_plot(patch, |plot| edits.apply_to_plot(plot));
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
        if dark {
            self.base_theme.clone().invert()
        } else {
            self.base_theme.clone()
        }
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

/// A sibling path to write to before renaming over `path`, so a save that
/// fails partway never leaves a truncated file where the document was.
fn temp_path_for(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    path.with_file_name(name)
}
