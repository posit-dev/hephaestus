//! Markdown images: a location in a label resolves against the
//! document's own directory rather than the process's, and a save
//! embeds what was resolved, so a reader without the files — Quick
//! Look's sandboxed preview is one — still draws the pixels.

use std::path::PathBuf;

use hephaestus::composition::{beside, Patch};
use hephaestus::document::{read_document, write_composition, ReadContext, WriteOptions};
use hephaestus::geometry::Size;
use hephaestus::plot::{Plot, PlotComposition};
use hephaestus::scene::recording::RecordingScene;
use hephaestus_viewer::channel::TabId;
use hephaestus_viewer::render::doc::OpenDoc;

/// A document whose composition title names `pixel.png` by relative
/// location, saved next to that pixel in a temp directory.
fn image_doc() -> (OpenDoc, PathBuf) {
    let dir = std::env::temp_dir().join(format!("hephaestus-embed-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    std::fs::write(
        dir.join("pixel.png"),
        hephaestus::image::encode_png(
            2,
            2,
            &[7u8, 8, 9, 255].repeat(4),
            hephaestus::image::PngCompression::Balanced,
            None,
        )
        .expect("the pixel encodes"),
    )
    .expect("the pixel writes");

    let layout = beside(Patch::new("a"), Patch::new("b"));
    let mut comp = PlotComposition::new(&layout);
    comp.attach_plot(Plot::new(&layout, "a"));
    comp.set_title("![](pixel.png)");
    // Titles render markdown only when the element opts in.
    let mut theme = comp.theme_ref().clone();
    theme.plot_title =
        hephaestus::plot::theme::Element::Set(hephaestus::plot::theme::TextElement {
            markdown: Some(true),
            ..Default::default()
        });
    comp.set_theme(theme);
    let bytes = write_composition(&comp, &WriteOptions::new()).expect("the composition writes");

    let path = dir.join("doc.hep");
    std::fs::write(&path, &bytes).expect("the document writes");
    let doc = OpenDoc::open(TabId(3), path.clone(), bytes, false).expect("the document reads");
    (doc, path)
}

#[test]
fn a_location_resolves_against_the_document_and_embeds_on_save() {
    let (mut doc, path) = image_doc();

    // Rendering the title resolves its image through the document's
    // directory: the registry records the location it read.
    let mut scene = RecordingScene::new();
    doc.comp.render(&mut scene, Size::new(400.0, 300.0), 144.0);
    assert!(
        doc.comp
            .image_registry_ref()
            .loaded_names()
            .contains(&"pixel.png".to_string()),
        "the title's image resolved against the document's directory"
    );

    doc.save().expect("saves");

    // The saved bytes carry the pixels — a fresh read registers the
    // image without ever touching the file's siblings.
    let bytes = std::fs::read(&path).expect("the save is on disk");
    let read = read_document(&bytes, ReadContext::builtin()).expect("the save re-reads");
    assert!(read.composition.image_registry_ref().contains("pixel.png"));

    let _ = std::fs::remove_dir_all(path.parent().expect("a temp dir"));
}
