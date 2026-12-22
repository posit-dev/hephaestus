//! The clipboard copy's payloads, which — apart from the optional PNG — need
//! no GPU, matching the destinations that matter most: Keynote and
//! Illustrator take the PDF, PowerPoint the SVG.

use std::path::PathBuf;

use hephaestus_viewer::channel::{TabId, ViewGeometry};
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
fn the_vector_flavors_are_well_formed_and_naturally_sized() {
    let doc = fixture_doc();
    let payloads = clipboard_payloads(&doc, None, None).expect("the payloads render");

    assert!(payloads.pdf.starts_with(b"%PDF-"), "not a pdf");
    assert!(payloads.pdf.ends_with(b"%%EOF\n") || payloads.pdf.ends_with(b"%%EOF"));

    let svg = String::from_utf8(payloads.svg.clone()).expect("the svg is utf-8");
    assert!(svg.starts_with("<?xml") || svg.starts_with("<svg"));
    assert!(svg.contains("<text"), "the svg holds no <text> element");

    // The clipboard negotiates types, never sizes, so the vector flavors
    // carry the document's own size — the hint the writer recorded, in
    // points. Both writers spell it in the same unit because both were
    // solved at 72 dpi.
    let (width, height) = doc.hints.size.expect("the fixture records a size");
    let pdf_text = String::from_utf8_lossy(&payloads.pdf);
    assert!(
        pdf_text.contains(&format!("/MediaBox [0 0 {width} {height}]")),
        "the pdf page is not the document's natural size"
    );
    assert!(
        svg.contains(&format!("{width}pt")),
        "the svg root is not the document's natural width"
    );
}

#[test]
fn a_view_geometry_sizes_the_payloads_to_what_is_on_screen() {
    let doc = fixture_doc();
    // An 800×600 px view at 96 dpi is 600×450 points — and what you see is
    // what you get, so the vector flavors carry that size rather than the
    // document's natural one.
    let geometry = ViewGeometry {
        width: 800,
        height: 600,
        dpi: 96.0,
    };
    let payloads = clipboard_payloads(&doc, None, Some(geometry)).expect("the payloads render");

    let pdf_text = String::from_utf8_lossy(&payloads.pdf);
    assert!(
        pdf_text.contains("/MediaBox [0 0 600 450]"),
        "the pdf page is not the view's size"
    );
    let svg = String::from_utf8(payloads.svg.clone()).expect("the svg is utf-8");
    assert!(
        svg.contains("600pt"),
        "the svg root is not the view's width"
    );
}

#[test]
fn the_png_flavor_is_the_only_one_that_needs_a_gpu() {
    let doc = fixture_doc();
    let payloads = clipboard_payloads(&doc, None, None).expect("the payloads render");
    assert!(
        payloads.png.is_none(),
        "a machine with no adapter should still copy the vectors"
    );
}
