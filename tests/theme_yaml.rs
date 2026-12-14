//! Smoke test for the `theme-yaml` feature: the YAML theme loader /
//! exporter lives in `agalma` (feature `yaml`, test suite and fixtures
//! there) and is re-exported through `hephaestus::plot::theme`. These
//! tests pin the forwarding itself.
#![cfg(feature = "theme-yaml")]

use hephaestus::plot::theme::{export_theme, load_theme, Theme};

#[test]
fn loader_is_reachable_through_the_theme_facade() {
    let theme = load_theme(
        r##"
complete: true
palette:
  paper: "#ffffff"
  ink: "#111111"
"##,
    )
    .unwrap();
    assert_eq!(
        theme.palette.ink,
        agalma::palette::Color::from_rgba8(0x11, 0x11, 0x11, 255)
    );
}

#[test]
fn exporter_is_reachable_through_the_theme_facade() {
    let yaml = export_theme(&Theme::default());
    let reloaded = load_theme(&yaml).unwrap();
    // The round trip quantizes anchors to 8-bit hex; compare the
    // palette entries that survive it exactly.
    assert_eq!(reloaded.palette.paper, Theme::default().palette.paper);
    assert_eq!(reloaded.palette.ink, Theme::default().palette.ink);
    assert_eq!(reloaded.palette.named, Theme::default().palette.named);
}
