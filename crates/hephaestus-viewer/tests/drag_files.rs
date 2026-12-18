//! The file a drag-out offers: one payload, named after the document, in a
//! fresh scratch directory. The native half of the gesture is the `drag`
//! crate's and is only exercised by hand.

use std::path::PathBuf;

use hephaestus_viewer::channel::TabId;
use hephaestus_viewer::drag::{materialize, DragFormat};
use hephaestus_viewer::render::doc::OpenDoc;
use hephaestus_viewer::render::export::clipboard_payloads;

const FIXTURE: &[u8] = include_bytes!("fixtures/document.hep");

fn fixture_doc() -> OpenDoc {
    let path = PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/document.hep"
    ));
    OpenDoc::open(TabId(1), path, FIXTURE.to_vec(), false).expect("the fixture reads")
}

#[test]
fn the_drag_file_is_the_platform_vector_flavor() {
    let doc = fixture_doc();
    let payloads = clipboard_payloads(&doc, None, None).expect("the payloads render");

    let file =
        materialize("My Plot: Q3", &payloads, DragFormat::Auto).expect("the file materializes");
    let bytes = std::fs::read(&file).expect("the file was written");
    let _ = std::fs::remove_dir_all(file.parent().expect("a scratch dir"));

    // Unsafe filename characters are replaced, and the flavor is the
    // platform's vector one.
    let name = file.file_name().expect("a file name").to_string_lossy();
    assert!(name.starts_with("My Plot- Q3."), "{name}");
    #[cfg(target_os = "macos")]
    assert!(
        name.ends_with(".pdf") && bytes.starts_with(b"%PDF-"),
        "{name}"
    );
    #[cfg(not(target_os = "macos"))]
    assert!(
        name.ends_with(".svg") && bytes.starts_with(b"<?xml") || bytes.starts_with(b"<svg"),
        "{name}"
    );
}

#[test]
fn a_new_drag_does_not_clobber_one_still_in_flight() {
    let doc = fixture_doc();
    let payloads = clipboard_payloads(&doc, None, None).expect("the payloads render");

    // Each drag gets its own scratch directory, so a second gesture — from
    // another window, while the first is still being dragged — never
    // deletes the file the OS is holding a path to.
    let first = materialize("first", &payloads, DragFormat::Auto).expect("the first drag");
    let second = materialize("second", &payloads, DragFormat::Auto).expect("the second drag");
    assert_ne!(first, second);
    assert!(first.exists(), "the second drag removed the first's file");
    assert!(second.exists());
    let _ = std::fs::remove_dir_all(first.parent().expect("a scratch dir"));
    let _ = std::fs::remove_dir_all(second.parent().expect("a scratch dir"));
}

#[test]
fn the_png_flavor_is_refused_without_a_gpu() {
    let doc = fixture_doc();
    let payloads = clipboard_payloads(&doc, None, None).expect("the payloads render");
    assert!(payloads.png.is_none(), "the fixture run has no renderer");
    let error = materialize("plot", &payloads, DragFormat::Png).expect_err("no raster, no drag");
    assert!(error.to_string().contains("GPU"), "{error}");
}
