//! Variable-font variations: shaping at a non-default instance must carry
//! the instance coordinates all the way to the scene
//! (`GlyphRun::normalized_coords`), and the raster backends must honor
//! them. The vector backends read the axis settings off the run's
//! `TextSource` instead and are covered elsewhere.
//!
//! Both tests look for any variable font on the machine and skip
//! gracefully where there is none — a CI box with only static faces has
//! nothing to measure.

use hephaestus::color::rgb8;
use hephaestus::scene::recording::{Op, RecordingScene};
use hephaestus::text::{FontVariation, TextRun, TextStyle};
use hephaestus::{Affine, Brush, PickId};

/// Variable families worth probing, in rough order of how likely a
/// machine is to have one.
const CANDIDATES: &[&str] = &[
    "SF Pro",
    "SF Pro Display",
    "SF Pro Text",
    "SF Compact",
    "New York",
    "Roboto Flex",
    "Inter",
    "Segoe UI Variable Text",
    "Source Sans 3",
    "Noto Sans",
    "Cascadia Code",
];

/// The coords recorded for `family` shaped at `wght` — empty when the
/// family does not resolve, or resolves to a non-variable face.
fn coords_at(family: &str, wght: f32) -> Vec<i16> {
    let style = TextStyle::new(40.0)
        .family(family)
        .variations([FontVariation::new(*b"wght", wght)]);
    let run = TextRun::new("Handgloves", &style, 96.0);
    let mut scene = RecordingScene::new();
    hephaestus::text::draw_text(
        &mut scene,
        &run,
        0.0,
        40.0,
        &Brush::Solid(rgb8(0, 0, 0)),
        Affine::IDENTITY,
        PickId::Skip,
    );
    let coords = scene
        .draw_ops()
        .find_map(|op| match op {
            Op::DrawGlyphs(run) if !run.normalized_coords.is_empty() => {
                Some(run.normalized_coords.clone())
            }
            _ => None,
        })
        .unwrap_or_default();
    coords
}

/// A variable family on this machine, if probing found one.
fn variable_family() -> Option<&'static str> {
    CANDIDATES
        .iter()
        .copied()
        .find(|family| !coords_at(family, 400.0).is_empty())
}

/// Shaping with a variation must put coordinates on the emitted glyph
/// runs, and a different instance must produce different coordinates —
/// the whole producer chain (style → parley → scene) in one assertion,
/// no GPU involved.
#[test]
fn shaped_variations_reach_the_scene_as_coords() {
    let Some(family) = variable_family() else {
        eprintln!("no variable font on this machine; skipping");
        return;
    };
    let light = coords_at(family, 100.0);
    let bold = coords_at(family, 900.0);
    assert!(
        !light.is_empty(),
        "{family} shaped at wght 100 recorded no coords"
    );
    assert_ne!(
        light, bold,
        "wght 100 and wght 900 must not locate the same instance"
    );
}

/// The sparse-strips backend rasterizes the varied instance, not the
/// default one: the same string at the weight axis's two ends must come
/// out as different pixels.
#[cfg(feature = "vello-hybrid")]
#[test]
fn the_hybrid_backend_rasterizes_the_varied_instance() {
    use hephaestus::backend::hybrid::HybridRenderer;
    use hephaestus::Renderer;

    let Some(family) = variable_family() else {
        eprintln!("no variable font on this machine; skipping");
        return;
    };
    let render_at = |wght: f32| {
        let style = TextStyle::new(64.0)
            .family(family)
            .variations([FontVariation::new(*b"wght", wght)]);
        let run = TextRun::new("Handgloves", &style, 96.0);
        let mut r = HybridRenderer::new().expect("hybrid renderer init");
        hephaestus::text::draw_text(
            r.scene(),
            &run,
            8.0,
            72.0,
            &Brush::Solid(rgb8(0, 0, 0)),
            Affine::IDENTITY,
            PickId::Skip,
        );
        let mut buf = vec![0u8; 400 * 100 * 4];
        r.render_to_buffer(400, 100, rgb8(255, 255, 255), &mut buf)
            .expect("render");
        buf
    };
    let light = render_at(100.0);
    let bold = render_at(900.0);
    let differing = light
        .iter()
        .zip(bold.iter())
        .filter(|(a, b)| a != b)
        .count();
    assert!(
        differing > 500,
        "{family} at wght 100 vs 900 changed only {differing} bytes"
    );
}

/// The compute-shader backend, same pin as the sparse-strips one.
#[cfg(feature = "vello")]
#[test]
fn the_vello_backend_rasterizes_the_varied_instance() {
    use hephaestus::backend::vello::VelloRenderer;
    use hephaestus::Renderer;

    let Some(family) = variable_family() else {
        eprintln!("no variable font on this machine; skipping");
        return;
    };
    let render_at = |wght: f32| {
        let style = TextStyle::new(64.0)
            .family(family)
            .variations([FontVariation::new(*b"wght", wght)]);
        let run = TextRun::new("Handgloves", &style, 96.0);
        let mut r = VelloRenderer::new().expect("vello renderer init");
        hephaestus::text::draw_text(
            r.scene(),
            &run,
            8.0,
            72.0,
            &Brush::Solid(rgb8(0, 0, 0)),
            Affine::IDENTITY,
            PickId::Skip,
        );
        let mut buf = vec![0u8; 400 * 100 * 4];
        r.render_to_buffer(400, 100, rgb8(255, 255, 255), &mut buf)
            .expect("render");
        buf
    };
    let light = render_at(100.0);
    let bold = render_at(900.0);
    let differing = light
        .iter()
        .zip(bold.iter())
        .filter(|(a, b)| a != b)
        .count();
    assert!(
        differing > 500,
        "{family} at wght 100 vs 900 changed only {differing} bytes"
    );
}
