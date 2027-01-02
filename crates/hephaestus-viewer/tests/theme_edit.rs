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

/// A fixture path no other test in this process shares: the name, the pid
/// and a per-call sequence number keep concurrent tests from colliding.
fn unique_path(name: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "hephaestus-test-{name}-{}-{n}.hep",
        std::process::id()
    ))
}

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

    let path = unique_path("two-patch");
    let doc = OpenDoc::open(TabId(2), path.clone(), bytes, false).expect("the document reads");
    (doc, path)
}

#[test]
fn a_patch_scope_edits_one_patches_theme_and_labels() {
    big_stack(|| {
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
    });
}

#[test]
fn an_unknown_patch_scope_is_rejected() {
    let (doc, _) = two_patch_doc();
    assert!(doc.theme_json_for(Some("nope")).is_err());
}

#[test]
fn label_slots_report_drawn_labels_and_empty_slots() {
    let (mut doc, path) = two_patch_doc();

    record_frame(&mut doc, 800, 600, 96.0);
    let slots = doc.label_slots_css(None).expect("a fresh frame has slots");

    // "Right" is patch b's plot title: the drawn text's own scope chain
    // says who it belongs to.
    let right = slots
        .labels
        .iter()
        .find(|slot| slot.text.as_deref() == Some("Right"))
        .expect("the drawn title is a slot");
    assert_eq!(right.scope.as_deref(), Some("b"));
    assert!(!right.placeholder);
    assert!(right.rect.is_some());

    // The document's empty title slot is listed — with no rect, since
    // nothing draws: the sidebar's list is its only handle.
    let title = slots
        .labels
        .iter()
        .find(|slot| slot.field == vec![serde_json::json!("title")] && slot.scope.is_none())
        .expect("the empty document title is listed");
    assert!(title.placeholder);
    assert_eq!(title.rect, None);
    assert_eq!(title.text, None);

    // Filling the title turns it into a drawn slot …
    let edits = hephaestus_viewer::render::doc::LabelEdits::from_json(&serde_json::json!({
        "title": "Real title",
        "subtitle": null,
        "caption": null,
    }))
    .unwrap();
    doc.set_labels_for(None, edits).unwrap();
    record_frame(&mut doc, 800, 600, 96.0);
    let slots = doc.label_slots_css(None).unwrap();
    let title = slots
        .labels
        .iter()
        .find(|slot| slot.field == vec![serde_json::json!("title")] && slot.scope.is_none())
        .unwrap();
    assert!(!title.placeholder);
    assert_eq!(title.text.as_deref(), Some("Real title"));
    assert!(title.rect.is_some());
    // … while slots still empty stay listed.
    assert!(slots
        .labels
        .iter()
        .any(|slot| slot.field == vec![serde_json::json!("caption")] && slot.placeholder));

    let _ = std::fs::remove_file(path);
}

#[test]
fn a_session_on_an_empty_slot_reserves_its_band() {
    let (mut doc, path) = two_patch_doc();

    // Sessions bind only to markdown-drawn slots — the flag the frontend
    // sets on an empty slot's element before beginning.
    let mut theme = doc.base_theme().clone();
    theme.title = Element::Set(hephaestus::plot::theme::TextElement {
        markdown: Some(true),
        ..Default::default()
    });
    doc.set_base_theme(theme);

    // Opening a session on an empty slot draws an invisible stand-in:
    // the layout makes room before any text lands, and the frame's
    // retained run gives the session a caret to blink.
    record_frame(&mut doc, 800, 600, 96.0);
    assert!(doc.begin_label_session(None, vec![serde_json::json!("title")]));
    assert_eq!(doc.comp.title_ref(), None);
    record_frame(&mut doc, 800, 600, 96.0);
    doc.refresh_session();
    assert!(doc.session_overlay().unwrap().1.is_some());

    // Typing replaces the stand-in with real text.
    use hephaestus_viewer::render::session::LabelOp;
    doc.session_op(LabelOp::InsertText {
        text: "Hi".to_string(),
    })
    .expect("the session is open");
    assert_eq!(doc.comp.title_ref(), Some("Hi"));

    // Cancelling restores the empty slot — band and stand-in gone.
    doc.end_label_session(false);
    assert_eq!(doc.comp.title_ref(), None);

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
fn a_patch_scope_lists_its_own_empty_slots() {
    let (mut doc, path) = two_patch_doc();
    record_frame(&mut doc, 800, 600, 96.0);
    let slots = doc
        .label_slots_css(Some("a"))
        .expect("a fresh frame has slots");

    // Patch a's empty title slot belongs to patch a's scope; patch b's
    // real title is a drawn slot either way, and no *document* empty
    // slot is listed for a patch query.
    let a_title = slots
        .labels
        .iter()
        .find(|slot| {
            slot.field == vec![serde_json::json!("title")] && slot.scope.as_deref() == Some("a")
        })
        .expect("patch a's empty title is listed");
    assert!(a_title.placeholder);
    assert_eq!(a_title.rect, None);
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

    let _ = std::fs::remove_file(path);
}

#[test]
fn slots_follow_the_canonical_chrome_order() {
    let (mut doc, path) = two_patch_doc();
    record_frame(&mut doc, 800, 600, 96.0);
    let slots = doc
        .label_slots_css(Some("b"))
        .expect("a fresh frame has slots");

    // Filled or empty, a patch's slots read title, subtitle, caption,
    // then the axis titles left / bottom / right / top — not drawn
    // labels first with the placeholders as a tail.
    let fields: Vec<String> = slots
        .labels
        .iter()
        .filter(|slot| slot.scope.as_deref() == Some("b"))
        .map(|slot| serde_json::to_string(&slot.field).unwrap())
        .collect();
    assert_eq!(
        fields,
        vec![
            r#"["title"]"#,
            r#"["subtitle"]"#,
            r#"["caption"]"#,
            r#"["axis","left"]"#,
            r#"["axis","bottom"]"#,
            r#"["axis","right"]"#,
            r#"["axis","top"]"#,
        ]
    );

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
    table_doc_anatomy(path, false)
}

/// The fixture, in either insertion mode: with `anatomy` the table's
/// free-text cells occupy the patch's shared anatomy bands (aligned
/// with a neighbor's chrome) rather than the table's own grid.
fn table_doc_anatomy(path: PathBuf, anatomy: bool) -> OpenDoc {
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
    let table = Table::new(&comp(), "summary")
        .cells(cells)
        .stub_column(0)
        .anatomy_chrome(anatomy);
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
    // Table labels are the table's patch scope's content: the document
    // scope carries none, and on the "summary" patch the table's
    // free-text cells are the scope's own title / subtitle / caption.
    let json = doc.labels_json();
    assert_eq!(json["tables"], serde_json::json!([]));
    let json = doc
        .labels_json_for(Some("summary"))
        .expect("the patch reads");
    assert_eq!(json["title"], serde_json::json!("Ticker summary"));
    assert_eq!(json["caption"], serde_json::json!("Source: simulated"));
    // A table has no axes: no axis titles are offered.
    assert_eq!(json["axis"]["left"], serde_json::json!(null));
    assert_eq!(json["tables"][0]["patch"], serde_json::json!("summary"));
    assert_eq!(
        json["tables"][0]["columns"]["1"],
        serde_json::json!("Close")
    );

    // An edit through the same JSON the sidebar sends lands on the cells,
    // the title slot and the column headers alike.
    let edits = LabelEdits::from_json(&serde_json::json!({
        "title": "Edited",
        "caption": "Source: simulated",
        "tables": [{
            "patch": "summary",
            "stub_head": "Symbol",
            "columns": { "1": "Last", "2": "Δ day" },
            "spanners": { "1": "Trading session" }
        }]
    }))
    .expect("labels JSON parses");
    doc.set_labels_for(Some("summary"), edits)
        .expect("the edit applies");

    let json = doc
        .labels_json_for(Some("summary"))
        .expect("the patch reads");
    assert_eq!(json["title"], serde_json::json!("Edited"));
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
    let slots = doc
        .label_slots_css(Some("summary"))
        .expect("a frame is recorded");
    let fields: Vec<_> = slots
        .labels
        .iter()
        .map(|slot| serde_json::Value::from(slot.field.clone()))
        .collect();
    for want in [
        serde_json::json!(["title"]),
        serde_json::json!(["caption"]),
        serde_json::json!(["tables", 0, "stub_head"]),
        serde_json::json!(["tables", 0, "spanners", "1"]),
        serde_json::json!(["tables", 0, "columns", "1"]),
        serde_json::json!(["tables", 0, "columns", "2"]),
    ] {
        assert!(fields.contains(&want), "missing editable slot {want}");
    }
    // Every table slot belongs to the table's own patch scope.
    for slot in &slots.labels {
        assert_eq!(slot.scope.as_deref(), Some("summary"), "{:?}", slot.field);
    }
    // No axis-title or empty slots: a table has no axes, and cells that
    // don't exist can't be created by editing.
    assert!(
        !fields
            .iter()
            .any(|f| f.get(0).and_then(|k| k.as_str()) == Some("axis")),
        "a table patch offers no axis titles"
    );
    assert!(slots.labels.iter().all(|slot| !slot.placeholder));
    // Body cells are data, not labels: no slot addresses them.
    assert!(
        !fields
            .iter()
            .any(|f| f.get(2).and_then(|k| k.as_str()) == Some("cells")),
        "body cells must not be editable slots"
    );

    // The slots read down the chrome's own shape: the free text first,
    // the grid-addressed labels last — column headers, spanners, stub
    // head.
    let fields: Vec<String> = slots
        .labels
        .iter()
        .map(|slot| serde_json::to_string(&slot.field).unwrap())
        .collect();
    assert_eq!(
        fields,
        vec![
            r#"["title"]"#,
            r#"["caption"]"#,
            r#"["tables",0,"columns","1"]"#,
            r#"["tables",0,"columns","2"]"#,
            r#"["tables",0,"spanners","1"]"#,
            r#"["tables",0,"stub_head"]"#,
        ]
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

    let path = unique_path("single-plot");
    let doc = OpenDoc::open(TabId(3), path.clone(), bytes, false).expect("the document reads");
    (doc, path)
}

#[test]
fn document_empty_slots_stay_on_the_composition_grid() {
    big_stack(|| {
        let (mut doc, _path) = single_plot_doc();
        record_frame(&mut doc, 800, 600, 96.0);
        let slots = doc.label_slots_css(None).expect("a fresh frame has slots");

        // Every empty slot belongs to the document scope — even the
        // bottom axis title, although the single plot could hold it.
        let empty: Vec<_> = slots
            .labels
            .iter()
            .filter(|slot| slot.placeholder)
            .collect();
        assert!(!empty.is_empty());
        assert!(
            empty.iter().all(|slot| slot.scope.is_none()),
            "document empty slots must not route onto the plot"
        );
        // All four axis sides get one — including bottom, whose plot has
        // the axis.
        for side in ["left", "right", "bottom", "top"] {
            assert!(
                empty
                    .iter()
                    .any(|slot| slot.field
                        == vec![serde_json::json!("axis"), serde_json::json!(side)]),
                "missing the {side} axis title slot"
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
        let slots = doc.label_slots_css(None).expect("a fresh frame has slots");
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

#[test]
fn adjustments_yaml_round_trips_a_part() {
    let mut doc = fixture_doc(fixture_path());
    // A fresh document carries no adjustments: an empty layer.
    assert_eq!(
        doc.adjustments_yaml(None).unwrap().trim(),
        "api_version: theme/1.0"
    );

    doc.apply_adjustments_yaml(None, "title: { size: 1.6 }\n")
        .unwrap();

    // The layer reads back as the difference it made…
    let reread = doc.adjustments_yaml(None).unwrap();
    assert!(
        reread.contains("title") && reread.contains("1.6"),
        "the applied part did not read back: {reread}"
    );
    // …and a comment-only document — what an emptied editor sends —
    // clears it.
    doc.apply_adjustments_yaml(None, "# nothing\n").unwrap();
    assert_eq!(
        doc.adjustments_yaml(None).unwrap().trim(),
        "api_version: theme/1.0"
    );
}

#[test]
fn adjustments_yaml_syntax_error_reports_its_line() {
    let mut doc = fixture_doc(fixture_path());
    let error = doc
        .apply_adjustments_yaml(None, "title:\n  size: [unclosed\n")
        .unwrap_err();
    // The failure is where the unclosed sequence ran out, line 3;
    // line 2 appears in the message only as context.
    assert_eq!(error.line, Some(3), "no parser line in {error:?}");
    assert_eq!(error.column, Some(1));
}

#[test]
fn adjustments_yaml_semantic_error_reports_its_key_path() {
    let mut doc = fixture_doc(fixture_path());
    let error = doc
        .apply_adjustments_yaml(None, "bogus_key: 1\n")
        .unwrap_err();
    // A document that parses but doesn't fit the vocabulary names the
    // key in the message and points at no line.
    assert!(error.line.is_none(), "a key-path error claimed a line");
    assert!(
        error.message.contains("bogus_key"),
        "the key path is missing from {error:?}"
    );
}

#[test]
fn installing_a_base_replays_the_adjustments() {
    let mut doc = fixture_doc(fixture_path());
    doc.apply_adjustments_yaml(None, "title: { size: 1.6 }\n")
        .unwrap();

    doc.try_install_base_theme(
        Theme::dark(),
        hephaestus_viewer::channel::BaseOrigin::Builtin("dark"),
    )
    .unwrap();

    // The layer reads back against the new anchor, unchanged…
    let reread = doc.adjustments_yaml(None).unwrap();
    assert!(
        reread.contains("title") && reread.contains("1.6"),
        "the adjustments did not survive the base swap: {reread}"
    );
    // …and the provenance moved to the installed base.
    let info = doc.theme_info_json();
    assert_eq!(info["base"], "dark");
}

#[test]
fn adopting_a_theme_syncs_base_parts_and_provenance() {
    let mut source = fixture_doc(fixture_path());
    source
        .try_install_base_theme(
            Theme::dark(),
            hephaestus_viewer::channel::BaseOrigin::Builtin("dark"),
        )
        .unwrap();
    source
        .apply_adjustments_yaml(None, "title: { size: 1.6 }\n")
        .unwrap();

    let mut target = fixture_doc(fixture_path());
    target.adopt_theme(source.theme_stack());

    // The stack crosses whole: the base reads as the picker's, the
    // adjustments ride along as its pristine-plus-edit state, and the
    // `extends` diff stays available.
    assert_eq!(target.base_theme(), source.base_theme());
    assert!(target.dirty);
    assert_eq!(target.theme_info_json(), source.theme_info_json());
    assert_eq!(
        target.adjustments_yaml(None).unwrap(),
        source.adjustments_yaml(None).unwrap(),
        "the adjustments layer did not survive the adoption"
    );
    // And it draws the same theme.
    assert_eq!(target.theme_json(), source.theme_json());
}

#[test]
fn reverting_discards_every_edit_and_clears_the_star() {
    let mut doc = fixture_doc(fixture_path());
    let original = doc.base_theme().clone();
    doc.try_install_base_theme(
        Theme::dark(),
        hephaestus_viewer::channel::BaseOrigin::Builtin("dark"),
    )
    .unwrap();
    doc.apply_adjustments_yaml(None, "title: { size: 1.6 }\n")
        .unwrap();
    assert!(doc.dirty);

    let bytes = doc.bytes.clone();
    doc.reload(bytes).expect("the document's own bytes read");

    assert_eq!(doc.base_theme(), &original);
    assert!(!doc.dirty);
    let info = doc.theme_info_json();
    assert_eq!(info["base"], serde_json::Value::Null);
    assert_eq!(info["parts"], serde_json::json!([]));
    assert_eq!(
        doc.adjustments_yaml(None).unwrap().trim(),
        "api_version: theme/1.0"
    );
}

#[test]
fn restoring_the_document_theme_replays_the_adjustments() {
    let mut doc = fixture_doc(fixture_path());
    doc.try_install_base_theme(
        Theme::dark(),
        hephaestus_viewer::channel::BaseOrigin::Builtin("dark"),
    )
    .unwrap();
    doc.apply_adjustments_yaml(None, "title: { size: 1.7 }\n")
        .unwrap();

    assert!(doc.try_restore_doc_theme().unwrap());

    // Edits made over the picker base are still there against the
    // restored document theme, and the provenance is gone again.
    let reread = doc.adjustments_yaml(None).unwrap();
    assert!(
        reread.contains("title") && reread.contains("1.7"),
        "the adjustments did not survive the restore: {reread}"
    );
    assert_eq!(doc.theme_info_json()["base"], serde_json::Value::Null);
}

#[test]
fn adjustments_yaml_patch_scope_edits_the_override() {
    let (mut doc, _path) = two_patch_doc();
    let patch = "a".to_string();

    // No override yet: an empty layer.
    assert_eq!(
        doc.adjustments_yaml(Some(&patch)).unwrap().trim(),
        "api_version: theme/1.0"
    );

    doc.apply_adjustments_yaml(Some(&patch), "title: { size: 1.4 }\n")
        .unwrap();
    let reread = doc.adjustments_yaml(Some(&patch)).unwrap();
    assert!(
        reread.contains("title") && reread.contains("1.4"),
        "the patch override did not read back: {reread}"
    );

    // The document scope is untouched by the patch's layer.
    assert_eq!(
        doc.adjustments_yaml(None).unwrap().trim(),
        "api_version: theme/1.0"
    );
}

/// The keywords `ui/yaml-schema.js` handles — walking refs and
/// branches for completion and hover, and interpreting the rest in
/// its CSP-safe validator. A schema keyword outside this set
/// silently degrades the editor, so the generator growing one fails
/// here.
const SCHEMA_KEYWORDS: &[&str] = &[
    "$schema",
    "$id",
    "$ref",
    "title",
    "description",
    "type",
    "properties",
    "items",
    "additionalProperties",
    "propertyNames",
    "required",
    "enum",
    "const",
    "anyOf",
    "pattern",
    "minimum",
    "maximum",
    "minItems",
    "maxItems",
    "minProperties",
    "maxProperties",
    "definitions",
];

/// Walk a schema object; keys under `properties` / `definitions` are
/// names, not keywords, so only their values are audited.
fn audit_schema(schema: &serde_json::Value, unknown: &mut Vec<String>) {
    let Some(object) = schema.as_object() else {
        return;
    };
    for (key, value) in object {
        match key.as_str() {
            "properties" | "definitions" => {
                if let Some(map) = value.as_object() {
                    for sub in map.values() {
                        audit_schema(sub, unknown);
                    }
                }
            }
            known if SCHEMA_KEYWORDS.contains(&known) => audit_schema(value, unknown),
            other => {
                if !unknown.iter().any(|seen| seen == other) {
                    unknown.push(other.to_string());
                }
                audit_schema(value, unknown);
            }
        }
    }
}

#[test]
fn the_schema_stays_within_the_yaml_editors_keyword_subset() {
    let schema: serde_json::Value =
        serde_json::from_str(&hephaestus::plot::theme::theme_schema_json())
            .expect("the schema is JSON");
    let mut unknown = Vec::new();
    audit_schema(&schema, &mut unknown);
    assert!(
        unknown.is_empty(),
        "schema keywords ui/yaml-schema.js does not walk: {unknown:?}"
    );
}

#[test]
fn a_table_label_session_opens_through_the_patch_override() {
    big_stack(|| table_label_session_body(false));
}

#[test]
fn an_anatomy_table_label_session_opens_through_the_patch_override() {
    big_stack(|| table_label_session_body(true));
}

/// The session-open flow in either insertion mode: the slots surface
/// identically whether the table's free-text cells sit in its own grid
/// or in the patch's shared anatomy bands.
fn table_label_session_body(anatomy: bool) {
    let mut doc = table_doc_anatomy(fixture_path(), anatomy);
    record_frame(&mut doc, 640, 400, 96.0);

    // The slots are the patch's, under the same fields in both modes.
    let slots = doc
        .label_slots_css(Some("summary"))
        .expect("a frame is recorded");
    let title = slots
        .labels
        .iter()
        .find(|slot| slot.field == vec![serde_json::json!("title")])
        .expect("the title slot is listed");
    assert_eq!(title.scope.as_deref(), Some("summary"));

    // Plain text: begin fails until the cell draws as markdown — the
    // retained layout is what the cursor binds to.
    assert!(!doc.begin_label_session(
        Some("summary".to_string()),
        vec![serde_json::json!("title")],
    ));

    // The frontend's retry path: set the slot's markdown flag through
    // the patch's theme override, then re-open against the next
    // frame. The override has to reach the *table* — an override
    // installed on plots alone leaves the cell plain and the session
    // can never open.
    let part = hephaestus::plot::theme::ThemePart {
        table: Some(hephaestus::plot::theme::TableThemePart {
            title: Some(Element::Set(hephaestus::plot::theme::TextElementPart {
                value: hephaestus::plot::theme::TextElement {
                    markdown: Some(true),
                    ..Default::default()
                },
                clears: Vec::new(),
            })),
            ..Default::default()
        }),
        ..Default::default()
    };
    doc.set_patch_theme("summary", Some(part))
        .expect("the override installs");
    // The sidebar reads the patch's override back from the table.
    let theme = doc
        .theme_json_for(Some("summary"))
        .expect("the patch has a theme");
    assert!(theme["override"]["table"]["title"].is_object());
    record_frame(&mut doc, 640, 400, 96.0);

    assert!(doc.begin_label_session(
        Some("summary".to_string()),
        vec![serde_json::json!("title")],
    ));
}

// ─── Composition scopes ─────────────────────────────────────────────

/// A nested-composition document: patch "a" (a titled plot) beside
/// patch "b" inside a composition named "inner".
fn nested_doc() -> (OpenDoc, PathBuf) {
    use hephaestus::composition::{beside, Composition, Patch, Span};
    use hephaestus::plot::{Plot, PlotComposition};

    let inner = || beside(Patch::new("a"), Patch::new("b")).id("inner");
    let layout = || {
        Composition::empty(1, 2)
            .place(1, 1, Span::cell(), inner())
            .place(1, 2, Span::cell(), Patch::new("c"))
    };
    let mut comp = PlotComposition::new(&layout());
    comp.attach_plot(Plot::new(&layout(), "a"));
    comp.attach_plot(Plot::new(&layout(), "b").title("Right"));
    let bytes =
        hephaestus::document::write_composition(&comp, &hephaestus::document::WriteOptions::new())
            .expect("the composition writes");

    let path = unique_path("nested");
    let doc = OpenDoc::open(TabId(3), path.clone(), bytes, false).expect("the document reads");
    (doc, path)
}

#[test]
fn a_composition_scope_edits_chrome_and_cascades_theme() {
    big_stack(|| {
        use hephaestus::color::rgb;
        use hephaestus::plot::theme::ThemePart;
        use hephaestus::PalettePart;

        let (mut doc, path) = nested_doc();

        // The scope tree names the composition between its patches.
        let tree = doc.comp.scope_tree();
        let inner = tree.iter().find(|e| e.id == "inner").expect("inner");
        assert_eq!(inner.kind, hephaestus::plot::ScopeKind::Composition);

        // Labels route to the composition's chrome.
        let labels = doc.labels_json_for(Some("inner")).unwrap();
        assert_eq!(labels["title"], serde_json::json!(null));
        let edits = hephaestus_viewer::render::doc::LabelEdits::from_json(&serde_json::json!({
            "title": "Figures",
            "caption": "Both panels",
        }))
        .unwrap();
        doc.set_labels_for(Some("inner"), edits).unwrap();
        assert_eq!(doc.comp.title_for("inner"), Some("Figures"));
        assert_eq!(doc.comp.caption_for("inner"), Some("Both panels"));
        // The patches inside keep their own labels.
        assert_eq!(doc.comp.plot("b").unwrap().title_ref(), Some("Right"));

        // A theme override lands on the composition's chrome and cascades
        // to every plot inside — and not outside it.
        let part = ThemePart {
            palette: Some(PalettePart {
                paper: Some(rgb(1.0, 0.0, 0.0)),
                ink: Some(rgb(0.0, 0.0, 0.0)),
                accent: Some(rgb(0.0, 0.0, 1.0)),
                ..PalettePart::default()
            }),
            ..ThemePart::default()
        };
        doc.set_patch_theme("inner", Some(part)).unwrap();
        assert!(doc.comp.theme_override_for("inner").is_some());
        assert!(doc.comp.plots_in("a")[0].theme_override_ref().is_some());
        assert!(doc.comp.plots_in("b")[0].theme_override_ref().is_some());
        // The sidebar reads the composition's override back from its chrome.
        let payload = doc.theme_json_for(Some("inner")).unwrap();
        assert!(!payload["override"]["palette"]["paper"].is_null());

        let _ = std::fs::remove_file(path);
    });
}

#[test]
fn a_composition_label_session_opens_through_the_scope_override() {
    big_stack(|| {
        let (mut doc, path) = nested_doc();
        // Give the composition a title to edit.
        let edits = hephaestus_viewer::render::doc::LabelEdits::from_json(&serde_json::json!({
            "title": "Figures",
        }))
        .unwrap();
        doc.set_labels_for(Some("inner"), edits).unwrap();
        record_frame(&mut doc, 800, 400, 96.0);

        // The drawn title surfaces as the composition scope's own slot —
        // distinct from patch b's plot title, which shares the field.
        let slots = doc
            .label_slots_css(Some("inner"))
            .expect("a frame is recorded");
        let title = slots
            .labels
            .iter()
            .find(|slot| {
                slot.field == vec![serde_json::json!("title")]
                    && slot.scope.as_deref() == Some("inner")
            })
            .expect("the composition's title slot is listed");
        assert!(!title.placeholder);

        // Plain text first; markdown through the scope's override second.
        assert!(
            !doc.begin_label_session(Some("inner".to_string()), vec![serde_json::json!("title")],)
        );
        let part = hephaestus::plot::theme::ThemePart {
            title: Some(Element::Set(hephaestus::plot::theme::TextElementPart {
                value: hephaestus::plot::theme::TextElement {
                    markdown: Some(true),
                    ..Default::default()
                },
                clears: Vec::new(),
            })),
            ..Default::default()
        };
        doc.set_patch_theme("inner", Some(part))
            .expect("the override installs");
        record_frame(&mut doc, 800, 400, 96.0);
        assert!(
            doc.begin_label_session(Some("inner".to_string()), vec![serde_json::json!("title")],)
        );

        let _ = std::fs::remove_file(path);
    });
}

#[test]
fn a_composition_scope_highlights_its_patches() {
    big_stack(|| {
        let (mut doc, path) = nested_doc();
        record_frame(&mut doc, 800, 400, 96.0);
        // The composition's highlight region is the union of the patches
        // inside it — "a" and "b" side by side, nothing of "c".
        let inner = doc.scope_rect_css("inner").expect("inner has bounds");
        let a = doc.scope_rect_css("a").expect("a has bounds");
        let b = doc.scope_rect_css("b").expect("b has bounds");
        assert_eq!(inner[0], a[0].min(b[0]));
        assert_eq!(inner[1], a[1].min(b[1]));
        let right = (a[0] + a[2]).max(b[0] + b[2]);
        let bottom = (a[1] + a[3]).max(b[1] + b[3]);
        assert!((inner[0] + inner[2] - right).abs() < 1e-6);
        assert!((inner[1] + inner[3] - bottom).abs() < 1e-6);

        let _ = std::fs::remove_file(path);
    });
}

#[test]
fn a_click_on_a_table_activates_its_patch() {
    big_stack(|| {
        let mut doc = table_doc(fixture_path());
        record_frame(&mut doc, 640, 400, 96.0);
        // The table title's slot rect is in CSS pixels over the canvas;
        // its center is a point that hits the table and nothing else.
        let slots = doc
            .label_slots_css(Some("summary"))
            .expect("a frame is recorded");
        let rect = slots
            .labels
            .iter()
            .find(|slot| slot.field == vec![serde_json::json!("title")])
            .and_then(|slot| slot.rect)
            .expect("the title slot has bounds");
        let (theme, patch) = doc
            .pick_at(rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0)
            .expect("a hit under the point");
        assert_eq!(patch.as_deref(), Some("summary"));
        assert_eq!(theme.as_deref(), Some("table.title"));
    });
}

#[test]
fn a_ternary_rail_title_is_editable_by_axis_id() {
    big_stack(|| {
        use hephaestus::composition::{beside, Patch};
        use hephaestus::plot::chrome::axis::{Axis, AxisPlacement, TernaryChannel};
        use hephaestus::plot::projection::{Projection, TernaryProjection};
        use hephaestus::plot::{Plot, PlotComposition};
        use hephaestus_viewer::render::doc::LabelEdits;

        let layout = beside(Patch::new("t"), Patch::new("spare"));
        let mut comp = PlotComposition::new(&layout);
        let mut plot = Plot::new(&layout, "t").projection(Projection::Ternary(
            TernaryProjection::new().channels("a", "b", "c"),
        ));
        let rail = plot
            .add_axis(Axis::rail("a", AxisPlacement::Ternary(TernaryChannel::Apex)).title("apex"));
        comp.attach_plot(plot);
        let bytes = hephaestus::document::write_composition(
            &comp,
            &hephaestus::document::WriteOptions::new(),
        )
        .expect("the composition writes");
        let path = unique_path("ternary-labels");
        let mut doc = OpenDoc::open(TabId(3), path.clone(), bytes, false).expect("it reads");

        // The drawn rail title is an editable slot — addressed by the
        // axis's id, since no side names it.
        record_frame(&mut doc, 800, 600, 96.0);
        let slots = doc
            .label_slots_css(Some("t"))
            .expect("a fresh frame has slots");
        let field = vec![
            serde_json::json!("axis_ids"),
            serde_json::json!(rail.raw().to_string()),
        ];
        let slot = slots
            .labels
            .iter()
            .find(|slot| slot.field == field)
            .expect("the rail title is a slot");
        assert_eq!(slot.scope.as_deref(), Some("t"));
        assert_eq!(slot.text.as_deref(), Some("apex"));
        assert!(slot.rect.is_some());

        // An edit written through the labels JSON lands on the rail and
        // reads back.
        let edits = LabelEdits::from_json(&serde_json::json!({
            "axis_ids": { rail.raw().to_string(): "vertex" },
        }))
        .unwrap();
        doc.set_labels_for(Some("t"), edits).unwrap();
        let json = doc.labels_json_for(Some("t")).unwrap();
        assert_eq!(json["axis_ids"][rail.raw().to_string()], "vertex");
        let plot = doc.comp.plot("t").expect("the plot");
        assert_eq!(plot.axis_title_for(rail), Some("vertex"));

        // Clearing empties the slot again, and it stays listed — the
        // sidebar's list is its only handle.
        let edits = LabelEdits::from_json(&serde_json::json!({
            "axis_ids": { rail.raw().to_string(): null },
        }))
        .unwrap();
        doc.set_labels_for(Some("t"), edits).unwrap();
        record_frame(&mut doc, 800, 600, 96.0);
        let slots = doc.label_slots_css(Some("t")).unwrap();
        let slot = slots
            .labels
            .iter()
            .find(|slot| slot.field == field)
            .expect("the emptied rail slot stays listed");
        assert!(slot.placeholder);
        assert_eq!(slot.text, None);

        let _ = std::fs::remove_file(path);
    });
}
