//! Exporting every open document into one folder, named after their files.
//!
//! Like the single export's vector half, this needs no GPU: the pass is
//! exercised with SVG, the format a machine with no adapter can still
//! write.

use std::path::PathBuf;

use hephaestus_viewer::channel::TabId;
use hephaestus_viewer::render::doc::OpenDoc;
use hephaestus_viewer::render::export::{export_all, ExportFormat, ExportSpec, SizeUnit};

const FIXTURE: &[u8] = include_bytes!("fixtures/document.hep");

fn doc(tab: u32, name: &str) -> OpenDoc {
    let path = PathBuf::from(format!("/some/dir/{name}.hep"));
    OpenDoc::open(TabId(tab), path, FIXTURE.to_vec(), false).expect("the fixture reads")
}

fn spec() -> ExportSpec {
    ExportSpec {
        format: ExportFormat::Svg,
        width: 7.0,
        height: 5.0,
        unit: SizeUnit::In,
        dpi: 300.0,
        jpeg_quality: 90,
        compression: None,
        outline_text: false,
        embed_fonts: false,
    }
}

/// A scratch dir per test, since tests in one binary run in parallel and a
/// shared one would be emptied from under a neighbor.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "hephaestus-viewer-test-{}-all-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a scratch dir");
    dir
}

#[test]
fn every_document_lands_named_after_its_file() {
    let docs = [doc(1, "reading"), doc(2, "trend")];
    let dir = scratch("named");
    let report = export_all(&docs, None, &spec(), &dir);

    assert_eq!(report.written.len(), 2, "{:?}", report.failed);
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    for name in ["reading.svg", "trend.svg"] {
        let path = dir.join(name);
        assert!(path.exists(), "{name} was not written");
        let text = std::fs::read_to_string(&path).expect("the file reads");
        assert!(text.contains("<svg"), "{name} is not an SVG");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_shared_stem_is_suffixed_rather_than_overwritten() {
    let docs = [doc(1, "plot"), doc(2, "plot"), doc(3, "plot")];
    let dir = scratch("stem");
    let report = export_all(&docs, None, &spec(), &dir);

    assert_eq!(report.written.len(), 3, "{:?}", report.failed);
    for name in ["plot.svg", "plot-2.svg", "plot-3.svg"] {
        assert!(dir.join(name).exists(), "{name} was not written");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn one_document_failing_does_not_stop_the_rest() {
    // PNG needs an adapter and there is none here, so both fail — the point
    // is that both are *reported*, by name, rather than the first aborting
    // the pass.
    let docs = [doc(1, "first"), doc(2, "second")];
    let dir = scratch("failing");
    let mut spec = spec();
    spec.format = ExportFormat::Png;
    let report = export_all(&docs, None, &spec, &dir);

    assert!(report.written.is_empty());
    assert_eq!(report.failed.len(), 2);
    assert_eq!(report.failed[0].name, "first.hep");
    assert_eq!(report.failed[1].name, "second.hep");
    assert!(
        report.failed[0].error.contains("GPU adapter"),
        "unhelpful message: {}",
        report.failed[0].error
    );

    let _ = std::fs::remove_dir_all(&dir);
}
