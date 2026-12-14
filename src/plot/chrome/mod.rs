//! Hephaestus-side rendering of axis and legend chrome.
//!
//! Scales are pure value mappers that live in [`crate::scales`]; this
//! module provides their visual rendering against
//! [`SceneBuilder`](crate::scene::SceneBuilder).

pub mod axis;
pub mod legend;
pub(crate) mod linear_axis;
pub mod panel;
pub mod polar;
pub mod strip;
pub(crate) mod text;

/// The font size a chrome slot's `Length::Rel` text size resolves
/// against — `theme.text.size_pt`, or the crate default when the theme
/// leaves it unset.
///
/// Every text-bearing chrome slot has to resolve its relative size
/// against the same parent, otherwise raising `theme.text.size_pt`
/// scales some slots and pins others.
pub(crate) fn root_text_pt(theme: &crate::plot::theme::Theme) -> f64 {
    use crate::plot::theme::DEFAULT_TEXT_SIZE_PT;
    theme
        .text
        .size_pt
        .map(|l| {
            l.resolve(
                DEFAULT_TEXT_SIZE_PT,
                crate::plot::theme::LengthAnchors::DEFAULT,
            )
        })
        .unwrap_or(DEFAULT_TEXT_SIZE_PT)
}

// ─── Filter-aware element fills ─────────────────────────────────────────────

use crate::brush::Brush;
use crate::filter::Filter;
use crate::geometry::{Affine, Rect, Shape as _};
use crate::path::{FillRule, Path};
use crate::pick::PickId;
use crate::plot::theme::{LengthAnchors, Palette};
use crate::scene::{SceneBuilder, SceneWarning};

/// Fill `path` with `brush`, honoring an element's filter.
///
/// A filter this build renders wraps the fill in a
/// [`SceneBuilder::push_filter_layer`]; anything else draws the fill
/// unfiltered and reports the dropped effect through the scene's
/// warning channel — the same degradation the backends apply, decided
/// here because the vocabulary is richer than the scene-level set.
///
/// `bounds` is the element's own px bounding rect: the layer clip is
/// inflated from it by the filter's reach, because the clip bounds the
/// filtered *result* — clipped to the element itself, a drop shadow
/// would vanish.
#[allow(clippy::too_many_arguments)]
pub(crate) fn fill_with_filter(
    scene: &mut dyn SceneBuilder,
    element_filter: Option<&agalma::filter::Filter>,
    fill_rule: FillRule,
    brush: &Brush,
    path: &Path,
    bounds: Rect,
    palette: &Palette,
    anchors: LengthAnchors,
    dpi: f64,
) {
    let fill = |scene: &mut dyn SceneBuilder| {
        scene.fill(fill_rule, Affine::IDENTITY, brush, None, path, PickId::Skip);
    };
    let Some(element_filter) = element_filter else {
        fill(scene);
        return;
    };
    // An inner glow is not a scene primitive — it is composed here, at
    // the one attachment point with a silhouette: stroke the path's
    // outline with the glow color, blur the stroke, and let the layer
    // clip cut the outward half. What remains is the color fading
    // inward from the edge.
    if let agalma::filter::Filter::Single(agalma::filter::FilterPrimitive::InnerGlow {
        width,
        std_dev,
        color,
    }) = element_filter
    {
        let px = |len: agalma::Length| len.resolve(anchors.line_width_pt, anchors) * dpi / 72.0;
        fill(scene);
        let brush = crate::brush::Brush::Solid(color.resolve(palette));
        scene.push_filter_layer(
            Filter::Blur {
                std_dev: px(*std_dev) as f32,
            },
            Affine::IDENTITY,
            path,
        );
        scene.stroke(
            &crate::stroke::Stroke::new(px(*width)),
            Affine::IDENTITY,
            &brush,
            None,
            path,
            PickId::Skip,
        );
        scene.pop_layer();
        return;
    }
    let resolved = match crate::filter::resolve_filter(element_filter, palette, anchors, dpi) {
        Ok(filter) => filter,
        Err(unsupported) => {
            scene.warn(SceneWarning::UnsupportedFilter {
                name: unsupported.kind,
            });
            fill(scene);
            return;
        }
    };
    let clip_path = crate::filter::filter_clip(&resolved, bounds).to_path(0.0);
    scene.push_filter_layer(resolved, Affine::IDENTITY, &clip_path);
    fill(scene);
    scene.pop_layer();
}

/// Draw a geom with an inner-glow effect: the marks' own edges carry
/// the glow color, fading inward.
///
/// A geom's silhouette is the union of its marks, which exists as no
/// declared path — so it is *derived*: the geom draws into a recording,
/// the recording's fill paths are the silhouette. The plain draw is
/// replayed, then one blur layer strokes every silhouette path with
/// the glow color, clipped to their union — the outward half of the
/// blur is cut, exactly as in the element-level recipe, at one filter
/// layer per geom rather than one per mark.
///
/// Fill-path geoms (`RectGeom`, `PointGeom`, `PolygonGeom`, …) get a
/// true inner glow. A geom that draws no fills has no silhouette to
/// glow inside, so it draws plain and reports through the scene's
/// warning channel.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_geom_inner_glow(
    scene: &mut dyn SceneBuilder,
    geom: &dyn crate::plot::Geom,
    ctx: &crate::plot::geom::GeomContext<'_>,
    width: agalma::Length,
    std_dev: agalma::Length,
    color: &crate::plot::theme::ThemeColor,
    palette: &Palette,
    anchors: LengthAnchors,
    dpi: f64,
) {
    use crate::scene::recording::{Op, RecordingScene};

    let mut recording = RecordingScene::new();
    geom.draw(&mut recording, ctx);

    // Bake each fill's transform into its path: a geom that draws under
    // a per-mark transform (PointGeom's `translate * scale`) has its
    // marks' geometry in marker-local coordinates, which neither the
    // silhouette nor the glow strokes may read raw.
    let mut marks: Vec<crate::path::Path> = Vec::new();
    let mut silhouette = crate::path::Path::new();
    for op in &recording.ops {
        if let Op::Fill {
            transform, path, ..
        } = op
        {
            let baked = if *transform == Affine::IDENTITY {
                path.clone()
            } else {
                *transform * path.clone()
            };
            silhouette.extend(baked.elements().iter().copied());
            marks.push(baked);
        }
    }

    // The marks themselves, plain — replay preserves pick scopes, so a
    // glowing geom hit-tests exactly like an unfiltered one.
    recording.replay(scene);

    if marks.is_empty() {
        scene.warn(SceneWarning::UnsupportedFilter { name: "inner-glow" });
        return;
    }

    let px = |len: agalma::Length| len.resolve(anchors.line_width_pt, anchors) * dpi / 72.0;
    let brush = crate::brush::Brush::Solid(color.resolve(palette));
    let stroke = crate::stroke::Stroke::new(px(width));
    scene.push_filter_layer(
        Filter::Blur {
            std_dev: px(std_dev) as f32,
        },
        Affine::IDENTITY,
        &silhouette,
    );
    // Stroking the baked paths with an identity transform keeps the
    // glow width uniform: under a mark's own transform the stroke width
    // would scale with the mark.
    for path in &marks {
        scene.stroke(&stroke, Affine::IDENTITY, &brush, None, path, PickId::Skip);
    }
    scene.pop_layer();
}
