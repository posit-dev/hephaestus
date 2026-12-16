//! The theme-editing seam: JSON out, JSON back in, a hit index that names
//! theme paths, and a save that persists the edit. CPU-only — the pick index
//! records into a `RecordingScene`, no adapter needed.

use std::path::PathBuf;

use hephaestus::geometry::Size;
use hephaestus::pick::PickIndexScene;
use hephaestus::plot::theme::{Element, Theme};
use hephaestus::scene::recording::RecordingScene;
use hephaestus_viewer::channel::{FrameSpec, TabId};
use hephaestus_viewer::render::doc::OpenDoc;

const FIXTURE: &[u8] = include_bytes!("fixtures/document.hep");

fn fixture_doc(path: PathBuf) -> OpenDoc {
    OpenDoc::open(TabId(1), path, FIXTURE.to_vec(), false).expect("the fixture reads")
}

fn fixture_path() -> PathBuf {
    PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/document.hep"
    ))
}

/// Draw the document CPU-only and hand the pick index over, the way
/// `Worker::draw` does.
fn record_frame(doc: &mut OpenDoc, width: u32, height: u32, dpi: f64) {
    let mut scene = PickIndexScene::new(RecordingScene::new(), true);
    doc.comp.render(
        &mut scene,
        Size::new(f64::from(width), f64::from(height)),
        dpi,
    );
    doc.record_pick(
        scene,
        FrameSpec {
            width,
            height,
            dpi,
            draft: false,
            seq: 1,
        },
    );
}

#[test]
fn the_theme_round_trips_through_json() {
    let doc = fixture_doc(fixture_path());
    let json = doc.theme_json();
    assert!(json.get("palette").is_some());
    assert!(json["plot"].get("axis").is_some());
    // rich_text serializes like any other field and round-trips untouched.
    assert!(json.get("rich_text").is_some());

    let decoded: Theme = serde_json::from_value(json).expect("the sidebar's JSON decodes");
    assert_eq!(&decoded, doc.base_theme());
}

#[test]
fn an_edit_marks_the_document_dirty_and_applies() {
    let mut doc = fixture_doc(fixture_path());
    assert!(!doc.dirty);

    let mut theme = doc.base_theme().clone();
    theme.plot.panel_background = Element::Blank;
    doc.set_base_theme(theme);

    assert!(doc.dirty);
    assert_eq!(
        doc.comp.theme_ref().plot.panel_background,
        Element::<hephaestus::plot::theme::RectElement>::Blank
    );
    // An edit invalidates the pick index: it describes geometry the new
    // theme may have moved.
    assert_eq!(doc.pick_at(10.0, 10.0).and_then(|(path, _)| path), None);
}

#[test]
fn a_saved_edit_survives_a_reload() {
    // Save writes to the document's own path, so work on a copy.
    let dir = std::env::temp_dir().join(format!("hephaestus-save-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("document.hep");
    std::fs::write(&path, FIXTURE).unwrap();

    let mut doc = fixture_doc(path.clone());
    let mut theme = doc.base_theme().clone();
    theme.plot.legend_spacing = hephaestus::plot::theme::Length::Abs(42.0);
    doc.set_base_theme(theme);
    doc.save().expect("save writes the copy");
    assert!(!doc.dirty);

    let reread = OpenDoc::open(TabId(2), path.clone(), std::fs::read(&path).unwrap(), false)
        .expect("the saved file reads");
    assert_eq!(
        reread.base_theme().plot.legend_spacing,
        hephaestus::plot::theme::Length::Abs(42.0)
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_click_finds_the_theme_element_under_it() {
    let mut doc = fixture_doc(fixture_path());
    // The fixture's minimal theme draws no panel background; give it one so
    // there is a panel to hit.
    let mut theme = doc.base_theme().clone();
    theme.plot.panel_background = Element::Set(hephaestus::plot::theme::RectElement {
        fill: Some(hephaestus::ThemeColor::Paper),
        ..Default::default()
    });
    doc.set_base_theme(theme);
    let (width, height, dpi) = (800u32, 600u32, 96.0);
    record_frame(&mut doc, width, height, dpi);

    // Sweep the frame and collect every theme path a click could hit. The
    // fixture is a plain scatter/line-style plot, so a panel background and
    // some axis chrome have to be in there somewhere.
    let mut paths = std::collections::BTreeSet::new();
    for y in (0..height).step_by(4) {
        for x in (0..width).step_by(4) {
            // The query takes CSS pixels; at 96 dpi those are device pixels.
            if let Some(path) = doc
                .pick_at(f64::from(x), f64::from(y))
                .and_then(|(path, _)| path)
            {
                paths.insert(path);
            }
        }
    }

    assert!(
        paths.contains("panel.background"),
        "panel background hit, got: {paths:?}"
    );
    assert!(
        paths.iter().any(|p| p.starts_with("axis.")),
        "some axis chrome hit, got: {paths:?}"
    );
}

/// Editing is not one-shot: repeated edits through the JSON seam each install,
/// and the pick index keeps answering after each edit's frame.
#[test]
fn repeated_edits_all_apply() {
    let mut doc = fixture_doc(fixture_path());

    for i in 0..3 {
        // What the sidebar does: take the JSON, edit it, hand it back.
        let mut json = doc.theme_json();
        json["plot"]["legend_spacing"] = serde_json::json!({ "Abs": 10.0 + f64::from(i) });
        let mut theme: Theme = serde_json::from_value(json).expect("edit decodes");
        theme.rich_text = doc.base_theme().rich_text.clone();
        theme.locale = doc.base_theme().locale.clone();
        doc.set_base_theme(theme);

        record_frame(&mut doc, 800, 600, 96.0);
        assert_eq!(
            doc.comp.theme_ref().plot.legend_spacing,
            hephaestus::plot::theme::Length::Abs(10.0 + f64::from(i)),
            "edit {i} is in the composition's theme"
        );

        let mut hit = None;
        for y in (0..600).step_by(8) {
            for x in (0..800).step_by(8) {
                if let Some(p) = doc
                    .pick_at(f64::from(x), f64::from(y))
                    .and_then(|(path, _)| path)
                {
                    hit = Some(p);
                    break;
                }
            }
            if hit.is_some() {
                break;
            }
        }
        assert!(hit.is_some(), "pick answers after edit {i}");
    }
}

#[test]
fn a_stale_pick_index_answers_nothing() {
    let mut doc = fixture_doc(fixture_path());
    record_frame(&mut doc, 800, 600, 96.0);

    // A reload bumps the generation; the recorded index is for the old one.
    doc.reload(FIXTURE.to_vec()).unwrap();
    assert_eq!(doc.pick_at(400.0, 300.0).and_then(|(path, _)| path), None);
}

// ─── Patch scopes ───────────────────────────────────────────────────────────

/// A two-patch document built in memory: a plain plot on "a", a titled one
/// on "b".
fn two_patch_doc() -> (OpenDoc, PathBuf) {
    use hephaestus::composition::{beside, Patch};
    use hephaestus::plot::{Plot, PlotComposition};

    let layout = beside(Patch::new("a"), Patch::new("b"));
    let mut comp = PlotComposition::new(&layout);
    comp.attach_plot(Plot::new(&layout, "a"));
    comp.attach_plot(Plot::new(&layout, "b").title("Right"));
    let bytes =
        hephaestus::document::write_composition(&comp, &hephaestus::document::WriteOptions::new())
            .expect("the composition writes");

    let path = std::env::temp_dir().join(format!("hephaestus-test-{}.hep", std::process::id()));
    let doc = OpenDoc::open(TabId(2), path.clone(), bytes, false).expect("the document reads");
    (doc, path)
}

#[test]
fn a_patch_scope_edits_one_patches_theme_and_labels() {
    use hephaestus::color::rgb;
    use hephaestus::plot::theme::ThemePart;
    use hephaestus::PalettePart;

    let (mut doc, path) = two_patch_doc();

    // The scope tree names both patches, "b" by its plot's title.
    let tree = doc.comp.scope_tree();
    assert_eq!(tree.len(), 2);
    assert_eq!(tree[0].id, "a");
    assert_eq!(tree[1].label, "Right");

    // Reading a patch's scope hands the sidebar both layers.
    let payload = doc.theme_json_for(Some("a")).unwrap();
    assert!(payload.get("document").is_some());
    assert!(payload["override"].is_null());

    // An override lands on "a"'s plot only.
    let part = ThemePart {
        palette: Some(PalettePart {
            paper: Some(rgb(1.0, 0.0, 0.0)),
            ink: Some(rgb(0.0, 0.0, 0.0)),
            accent: Some(rgb(0.0, 0.0, 1.0)),
            ..PalettePart::default()
        }),
        ..ThemePart::default()
    };
    doc.set_patch_theme("a", Some(part)).unwrap();
    assert!(doc.comp.plots_in("a")[0].theme_override_ref().is_some());
    assert!(doc.comp.plots_in("b")[0].theme_override_ref().is_none());
    assert!(doc.dirty);

    // Labels route to the patch's own plot.
    let labels = doc.labels_json_for(Some("b")).unwrap();
    assert_eq!(labels["title"], serde_json::json!("Right"));
    let edits = hephaestus_viewer::render::doc::LabelEdits::from_json(&serde_json::json!({
        "title": "Renamed",
    }))
    .unwrap();
    doc.set_labels_for(Some("b"), edits).unwrap();
    assert_eq!(doc.comp.plot("b").unwrap().title_ref(), Some("Renamed"));
    assert_eq!(doc.comp.plot("a").unwrap().title_ref(), None);

    // A save replays both onto the fresh read the file is written from.
    doc.save().unwrap();
    let read = hephaestus::document::read_document(
        &doc.bytes,
        hephaestus::document::ReadContext::builtin(),
    )
    .expect("the saved bytes read");
    assert!(read.composition.plots_in("a")[0]
        .theme_override_ref()
        .is_some());
    assert_eq!(
        read.composition.plot("b").unwrap().title_ref(),
        Some("Renamed")
    );

    let _ = std::fs::remove_file(path);
}

#[test]
fn an_unknown_patch_scope_is_rejected() {
    let (doc, _) = two_patch_doc();
    assert!(doc.theme_json_for(Some("nope")).is_err());
}

#[test]
fn label_slots_report_drawn_labels_and_placeholders() {
    let (mut doc, path) = two_patch_doc();

    // Edit mode on the document scope: unset slots render as real labels.
    doc.set_label_placeholders(Some(None));
    record_frame(&mut doc, 800, 600, 96.0);
    let slots = doc.label_slots_css().expect("a fresh frame has slots");

    // "Right" is patch b's plot title: the drawn text's own scope chain
    // says who it belongs to — and a real title is no placeholder.
    let right = slots
        .labels
        .iter()
        .find(|slot| slot.text.as_deref() == Some("Right"))
        .expect("the drawn title is a slot");
    assert_eq!(right.scope.as_deref(), Some("b"));
    assert!(!right.placeholder);

    // The document title placeholder routes to the root chrome (two
    // patches — no single plot), drawn and laid out like any title.
    let title = slots
        .labels
        .iter()
        .find(|slot| slot.field == vec![serde_json::json!("title")] && slot.scope.is_none())
        .expect("the document title placeholder was drawn");
    assert!(title.placeholder);
    assert_eq!(title.text.as_deref(), Some("Title"));

    // Typing into the placeholder slot replaces the sentinel …
    let edits = hephaestus_viewer::render::doc::LabelEdits::from_json(&serde_json::json!({
        "title": "Real title",
        "subtitle": null,
        "caption": null,
    }))
    .unwrap();
    doc.set_labels_for(None, edits).unwrap();
    record_frame(&mut doc, 800, 600, 96.0);
    let slots = doc.label_slots_css().unwrap();
    let title = slots
        .labels
        .iter()
        .find(|slot| slot.field == vec![serde_json::json!("title")] && slot.scope.is_none())
        .unwrap();
    assert!(!title.placeholder);
    assert_eq!(title.text.as_deref(), Some("Real title"));
    // … while slots still empty keep their placeholders.
    assert!(slots
        .labels
        .iter()
        .any(|slot| slot.field == vec![serde_json::json!("caption")] && slot.placeholder));

    // Leaving edit mode strips the remaining sentinels from the
    // composition — nothing placeholder-shaped survives to a save.
    doc.set_label_placeholders(None);
    record_frame(&mut doc, 800, 600, 96.0);
    let slots = doc.label_slots_css().unwrap();
    assert!(slots.labels.iter().all(|slot| !slot.placeholder));
    assert_eq!(doc.comp.title_ref(), Some("Real title"));
    assert_eq!(doc.comp.caption_ref(), None);

    let _ = std::fs::remove_file(path);
}

#[test]
fn a_session_on_a_placeholder_keeps_its_layout_space() {
    let (mut doc, path) = two_patch_doc();

    // Sessions bind only to markdown-drawn slots.
    let mut theme = doc.base_theme().clone();
    theme.title = Element::Set(hephaestus::plot::theme::TextElement {
        markdown: Some(true),
        ..Default::default()
    });
    doc.set_base_theme(theme);

    doc.set_label_placeholders(Some(None));
    record_frame(&mut doc, 800, 600, 96.0);
    let before = doc.label_slots_css().unwrap();
    let before = before
        .labels
        .iter()
        .find(|slot| slot.field == vec![serde_json::json!("title")] && slot.scope.is_none())
        .expect("the document title placeholder was drawn")
        .rect;

    // Opening the session empties the slot; the first write-through (any
    // op) applies that, and the invisible sentinel takes over the space.
    assert!(doc.begin_label_session(None, vec![serde_json::json!("title")]));
    doc.session_op(hephaestus_viewer::render::session::LabelOp::Preedit {
        text: String::new(),
    })
    .expect("the session is open");
    record_frame(&mut doc, 800, 600, 96.0);

    // The canvas holds the invisible stand-in: the label itself is
    // untouched (placeholders never borrow the real slot), but the title
    // band is still solved and reserved.
    assert_eq!(doc.comp.title_ref(), None);
    let during = doc.label_slots_css().unwrap();
    let during = during
        .labels
        .iter()
        .find(|slot| slot.field == vec![serde_json::json!("title")] && slot.scope.is_none())
        .expect("the session's slot still draws — the space is reserved");
    // label_slots reports placeholder slots by their sentinel word; the
    // session's slot is no exception. What matters is the geometry: the
    // slot rect unions drawn ink, so its width shrinks with the
    // invisible stand-in — but the band the layout reserves (top and
    // height) is unchanged, and the ink stays centred in it.
    assert_eq!(during.rect[1], before[1], "same band top");
    assert_eq!(during.rect[3], before[3], "same band height");
    let centre = |r: [f64; 4]| r[0] + r[2] / 2.0;
    assert!(
        (centre(during.rect) - centre(before)).abs() < 5.0,
        "the invisible stand-in keeps the label's centre"
    );

    // Ending the session with the slot still empty restores the placeholder.
    doc.end_label_session(true);
    record_frame(&mut doc, 800, 600, 96.0);
    let after = doc.label_slots_css().unwrap();
    let after = after
        .labels
        .iter()
        .find(|slot| slot.field == vec![serde_json::json!("title")] && slot.scope.is_none())
        .expect("the placeholder returns");
    assert!(after.placeholder);
    assert_eq!(after.text.as_deref(), Some("Title"));

    let _ = std::fs::remove_file(path);
}

#[test]
fn typing_ahead_of_the_frame_does_not_crash() {
    use hephaestus_viewer::render::session::LabelOp;
    let (mut doc, path) = two_patch_doc();
    let mut theme = doc.base_theme().clone();
    theme.title = Element::Set(hephaestus::plot::theme::TextElement {
        markdown: Some(true),
        ..Default::default()
    });
    doc.set_base_theme(theme);
    doc.set_label_placeholders(Some(None));
    record_frame(&mut doc, 800, 600, 96.0);

    // Each op is answered against the *previous* frame's layout — the
    // frame carrying the edit is drawn after. Typing past the stale
    // run's mapped source end must not slice out of bounds (this
    // crashed the render thread on the second keystroke).
    assert!(doc.begin_label_session(None, vec![serde_json::json!("title")]));
    for ch in ["H", "e", "l", "l", "o"] {
        doc.session_op(LabelOp::InsertText { text: ch.into() })
            .expect("session alive");
        record_frame(&mut doc, 800, 600, 96.0);
        doc.refresh_session();
        assert!(doc.session_overlay().is_some());
    }
    assert_eq!(doc.comp.title_ref(), Some("Hello"));

    let _ = std::fs::remove_file(path);
}

#[test]
fn a_patch_scope_injects_placeholders_onto_its_own_plot() {
    let (mut doc, path) = two_patch_doc();
    doc.set_label_placeholders(Some(Some("a".to_string())));
    record_frame(&mut doc, 800, 600, 96.0);
    let slots = doc.label_slots_css().expect("a fresh frame has slots");

    // Patch a's title placeholder belongs to patch a's scope; patch b's
    // real title is untouched, and no document placeholder is drawn.
    let a_title = slots
        .labels
        .iter()
        .find(|slot| {
            slot.field == vec![serde_json::json!("title")] && slot.scope.as_deref() == Some("a")
        })
        .expect("patch a's title placeholder was drawn");
    assert!(a_title.placeholder);
    let right = slots
        .labels
        .iter()
        .find(|slot| slot.text.as_deref() == Some("Right"))
        .unwrap();
    assert!(!right.placeholder);
    assert!(slots
        .labels
        .iter()
        .all(|slot| !(slot.placeholder && slot.scope.is_none())));

    // Off again: patch a's plot carries no sentinel.
    doc.set_label_placeholders(None);
    assert_eq!(doc.comp.plot("a").unwrap().title_ref(), None);

    let _ = std::fs::remove_file(path);
}

/// Run `f` on a thread with a large stack: reading a document back
/// deserializes the theme tree, whose serde recursion overflows a test
/// thread's default stack in debug builds.
fn big_stack(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(f)
        .expect("spawn")
        .join()
        .expect("no panic");
}

/// A document whose content is a table, built and written in-code so the
/// table-label seam has a fixture without a new binary file.
fn table_doc(path: PathBuf) -> OpenDoc {
    use hephaestus::composition::{beside, Patch};
    use hephaestus::document::{write_composition, WriteOptions};
    use hephaestus::plot::{PlotComposition, Table, TableCell, TableCellKind};

    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    use TableCellKind::*;
    let cells = vec![
        TableCell::new(Title, 0, 0, "Ticker summary").span(1, 3),
        TableCell::new(Spanner, 1, 1, "Session").span(1, 2),
        TableCell::new(StubHead, 2, 0, "Ticker"),
        TableCell::new(ColumnLabel, 2, 1, "Close"),
        TableCell::new(ColumnLabel, 2, 2, "Change"),
        TableCell::new(Stub { row: 0 }, 3, 0, "ACME"),
        TableCell::new(Body { row: 0 }, 3, 1, "72.41"),
        TableCell::new(Body { row: 0 }, 3, 2, "+1.2%"),
        TableCell::new(Caption, 4, 0, "Source: simulated").span(1, 3),
    ];
    let table = Table::new(&comp(), "summary").cells(cells).stub_column(0);
    let view = PlotComposition::new(&comp())
        .theme(Theme::minimal())
        .with_table(table);
    let bytes = write_composition(&view, &WriteOptions::new()).expect("a table is writable");
    OpenDoc::open(TabId(1), path, bytes, false).expect("the document reads")
}

#[test]
fn table_labels_round_trip_through_the_labels_json() {
    big_stack(table_labels_round_trip_body);
}

fn table_labels_round_trip_body() {
    use hephaestus_viewer::render::doc::LabelEdits;

    let mut doc = table_doc(fixture_path());
    let json = doc.labels_json();
    assert_eq!(json["tables"][0]["patch"], serde_json::json!("summary"));
    assert_eq!(
        json["tables"][0]["title"],
        serde_json::json!("Ticker summary")
    );
    assert_eq!(
        json["tables"][0]["columns"]["1"],
        serde_json::json!("Close")
    );

    // An edit through the same JSON the sidebar sends lands on the cells,
    // the title slot and the column headers alike.
    let edits = LabelEdits::from_json(&serde_json::json!({
        "tables": [{
            "patch": "summary",
            "title": "Edited",
            "caption": "Source: simulated",
            "stub_head": "Symbol",
            "columns": { "1": "Last", "2": "Δ day" },
            "spanners": { "1": "Trading session" }
        }]
    }))
    .expect("labels JSON parses");
    doc.set_labels_for(None, edits).expect("the edit applies");

    let json = doc.labels_json();
    assert_eq!(json["tables"][0]["title"], serde_json::json!("Edited"));
    assert_eq!(json["tables"][0]["stub_head"], serde_json::json!("Symbol"));
    assert_eq!(json["tables"][0]["columns"]["1"], serde_json::json!("Last"));
    assert_eq!(
        json["tables"][0]["columns"]["2"],
        serde_json::json!("Δ day")
    );
    assert_eq!(
        json["tables"][0]["spanners"]["1"],
        serde_json::json!("Trading session")
    );
}

#[test]
fn table_labels_surface_as_editable_slots() {
    big_stack(table_labels_surface_body);
}

fn table_labels_surface_body() {
    let mut doc = table_doc(fixture_path());
    record_frame(&mut doc, 640, 400, 96.0);
    let slots = doc.label_slots_css().expect("a frame is recorded");
    let fields: Vec<_> = slots
        .labels
        .iter()
        .map(|slot| serde_json::Value::from(slot.field.clone()))
        .collect();
    for want in [
        serde_json::json!(["tables", 0, "title"]),
        serde_json::json!(["tables", 0, "caption"]),
        serde_json::json!(["tables", 0, "stub_head"]),
        serde_json::json!(["tables", 0, "spanners", "1"]),
        serde_json::json!(["tables", 0, "columns", "1"]),
        serde_json::json!(["tables", 0, "columns", "2"]),
    ] {
        assert!(fields.contains(&want), "missing editable slot {want}");
    }
    // Body cells are data, not labels: no slot addresses them.
    assert!(
        !fields
            .iter()
            .any(|f| f.get(2).and_then(|k| k.as_str()) == Some("cells")),
        "body cells must not be editable slots"
    );
}

/// A document that is a single bare plot with one axis: the case the
/// document-scope placeholder routing used to divert onto the plot.
fn single_plot_doc() -> (OpenDoc, PathBuf) {
    use hephaestus::composition::{beside, Patch};
    use hephaestus::plot::chrome::axis::{Axis, AxisPlacement};
    use hephaestus::plot::{Plot, PlotComposition};
    use hephaestus::scales::chrome::AxisSide;

    let layout = beside(Patch::new("only"), Patch::new("spare"));
    let mut plot = Plot::new(&layout, "only").title("Plot title");
    plot.add_axis(Axis::rail("x", AxisPlacement::Cartesian(AxisSide::Bottom)));
    let mut comp = PlotComposition::new(&layout);
    comp.attach_plot(plot);
    let bytes =
        hephaestus::document::write_composition(&comp, &hephaestus::document::WriteOptions::new())
            .expect("the composition writes");

    let path = std::env::temp_dir().join(format!("hephaestus-test-{}.hep", std::process::id()));
    let doc = OpenDoc::open(TabId(3), path.clone(), bytes, false).expect("the document reads");
    (doc, path)
}

#[test]
fn document_placeholders_stay_on_the_composition_grid() {
    big_stack(|| {
        let (mut doc, _path) = single_plot_doc();
        doc.set_label_placeholders(Some(None));
        record_frame(&mut doc, 800, 600, 96.0);
        let slots = doc.label_slots_css().expect("a fresh frame has slots");

        // Every placeholder belongs to the document scope — even the
        // bottom axis title, although the single plot could hold it.
        let placeholders: Vec<_> = slots
            .labels
            .iter()
            .filter(|slot| slot.placeholder)
            .collect();
        assert!(!placeholders.is_empty());
        assert!(
            placeholders.iter().all(|slot| slot.scope.is_none()),
            "document placeholders must not route onto the plot"
        );
        // All four axis sides get one, drawn through the composition
        // chrome's slots — including bottom, whose plot has the axis.
        for side in ["left", "right", "bottom", "top"] {
            assert!(
                placeholders
                    .iter()
                    .any(|slot| slot.field
                        == vec![serde_json::json!("axis"), serde_json::json!(side)]),
                "missing the {side} axis title placeholder"
            );
        }
    });
}

#[test]
fn plot_labels_are_patch_scope_not_document_scope() {
    big_stack(|| {
        let (mut doc, _path) = single_plot_doc();

        // The plot's own title is not the document scope's: the document
        // scope holds composition chrome only.
        let json = doc.labels_json();
        assert!(json["title"].is_null());

        // On canvas the drawn title surfaces under its patch's scope.
        record_frame(&mut doc, 800, 600, 96.0);
        let slots = doc.label_slots_css().expect("a fresh frame has slots");
        let title = slots
            .labels
            .iter()
            .find(|slot| slot.text.as_deref() == Some("Plot title"))
            .expect("the drawn title is a slot");
        assert_eq!(title.scope.as_deref(), Some("only"));

        // A document-scope title edit lands on the composition chrome and
        // leaves the plot's own title alone.
        let edits = hephaestus_viewer::render::doc::LabelEdits::from_json(&serde_json::json!({
            "title": "Document title",
        }))
        .unwrap();
        doc.set_labels_for(None, edits).unwrap();
        assert_eq!(doc.comp.title_ref(), Some("Document title"));
        assert_eq!(
            doc.comp
                .plot("only")
                .and_then(hephaestus::plot::Plot::title_ref),
            Some("Plot title")
        );
    });
}
