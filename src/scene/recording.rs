//! A `SceneBuilder` that records every call into an owned op list.
//!
//! Used to replay scenes into vector backends (SVG, PDF) that don't fit the
//! "render to RGBA8 buffer" shape. The op enum is intentionally exhaustive —
//! adding a new variant means SVG/PDF emitters need to handle it.

use super::{Decorations, Glyph, GlyphRun, SceneBuilder, TextGroup, TextSource};
use crate::blend::BlendMode;
use crate::brush::{Brush, Image, Sampling};
use crate::geometry::Affine;
use crate::mesh::Mesh;
use crate::path::{FillRule, Path};
use crate::pick::{PickId, PickScope};
use crate::stroke::Stroke;
use agalma::text::FontRequest;

/// One captured draw operation.
#[derive(Debug, Clone)]
pub enum Op {
    Fill {
        rule: FillRule,
        transform: Affine,
        brush: Brush,
        brush_transform: Option<Affine>,
        path: Path,
        pick_id: PickId,
    },
    Stroke {
        stroke: Stroke,
        transform: Affine,
        brush: Brush,
        brush_transform: Option<Affine>,
        path: Path,
        pick_id: PickId,
    },
    DrawImage {
        image: Image,
        transform: Affine,
        sampling: Sampling,
        alpha: f32,
        pick_id: PickId,
    },
    DrawGlyphs(OwnedGlyphRun),
    DrawMesh {
        mesh: Mesh,
        transform: Affine,
        pick_id: PickId,
    },
    PushLayer {
        blend: BlendMode,
        alpha: f32,
        transform: Affine,
        clip: Path,
    },
    PushFilterLayer {
        filter: crate::filter::Filter,
        transform: Affine,
        clip: Path,
    },
    PopLayer,
    PushPickScope {
        scope: PickScope,
    },
    PopPickScope,
}

/// Owned counterpart of `GlyphRun<'_>` for storage in `Op::DrawGlyphs`.
#[derive(Debug, Clone)]
pub struct OwnedGlyphRun {
    pub font: super::Font,
    pub font_size: f32,
    pub transform: Affine,
    pub glyph_transform: Option<Affine>,
    pub brush: Brush,
    pub brush_alpha: f32,
    pub hint: bool,
    pub glyphs: Vec<Glyph>,
    /// See [`super::GlyphRun::normalized_coords`].
    pub normalized_coords: Vec<i16>,
    /// `None` means fill the glyph outlines; `Some(stroke)` means
    /// stroke them.
    pub style: Option<crate::stroke::Stroke>,
    /// Owned counterpart of `TextSource`. Boxed to keep `Op` small:
    /// a `FontRequest` carries three `Vec`s, which would
    /// otherwise make `DrawGlyphs` dominate the enum's size.
    pub source: Option<Box<OwnedTextSource>>,
    pub pick_id: PickId,
}

/// `Brush` has no `PartialEq` (float fields throughout), so ops compare
/// brushes with zygos's structural [`Brush::key_eq`].
impl PartialEq for Op {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Op::Fill {
                    rule: r1,
                    transform: t1,
                    brush: b1,
                    brush_transform: bt1,
                    path: p1,
                    pick_id: i1,
                },
                Op::Fill {
                    rule: r2,
                    transform: t2,
                    brush: b2,
                    brush_transform: bt2,
                    path: p2,
                    pick_id: i2,
                },
            ) => r1 == r2 && t1 == t2 && b1.key_eq(b2) && bt1 == bt2 && p1 == p2 && i1 == i2,
            (
                Op::Stroke {
                    stroke: s1,
                    transform: t1,
                    brush: b1,
                    brush_transform: bt1,
                    path: p1,
                    pick_id: i1,
                },
                Op::Stroke {
                    stroke: s2,
                    transform: t2,
                    brush: b2,
                    brush_transform: bt2,
                    path: p2,
                    pick_id: i2,
                },
            ) => s1 == s2 && t1 == t2 && b1.key_eq(b2) && bt1 == bt2 && p1 == p2 && i1 == i2,
            (
                Op::DrawImage {
                    image: im1,
                    transform: t1,
                    sampling: s1,
                    alpha: a1,
                    pick_id: i1,
                },
                Op::DrawImage {
                    image: im2,
                    transform: t2,
                    sampling: s2,
                    alpha: a2,
                    pick_id: i2,
                },
            ) => im1 == im2 && t1 == t2 && s1 == s2 && a1 == a2 && i1 == i2,
            (Op::DrawGlyphs(g1), Op::DrawGlyphs(g2)) => g1 == g2,
            (
                Op::DrawMesh {
                    mesh: m1,
                    transform: t1,
                    pick_id: i1,
                },
                Op::DrawMesh {
                    mesh: m2,
                    transform: t2,
                    pick_id: i2,
                },
            ) => m1 == m2 && t1 == t2 && i1 == i2,
            (
                Op::PushLayer {
                    blend: b1,
                    alpha: a1,
                    transform: t1,
                    clip: c1,
                },
                Op::PushLayer {
                    blend: b2,
                    alpha: a2,
                    transform: t2,
                    clip: c2,
                },
            ) => b1 == b2 && a1 == a2 && t1 == t2 && c1 == c2,
            (
                Op::PushFilterLayer {
                    filter: f1,
                    transform: t1,
                    clip: c1,
                },
                Op::PushFilterLayer {
                    filter: f2,
                    transform: t2,
                    clip: c2,
                },
            ) => f1 == f2 && t1 == t2 && c1 == c2,
            (Op::PopLayer, Op::PopLayer) => true,
            (Op::PushPickScope { scope: s1 }, Op::PushPickScope { scope: s2 }) => s1 == s2,
            (Op::PopPickScope, Op::PopPickScope) => true,
            _ => false,
        }
    }
}

/// See [`Op`]'s impl for why brushes compare with [`Brush::key_eq`].
impl PartialEq for OwnedGlyphRun {
    fn eq(&self, other: &Self) -> bool {
        self.font == other.font
            && self.font_size == other.font_size
            && self.transform == other.transform
            && self.glyph_transform == other.glyph_transform
            && self.brush.key_eq(&other.brush)
            && self.brush_alpha == other.brush_alpha
            && self.hint == other.hint
            && self.glyphs == other.glyphs
            && self.style == other.style
            && self.source == other.source
            && self.pick_id == other.pick_id
    }
}

/// Owned counterpart of `TextSource<'_>` for storage in `Op::DrawGlyphs`.
#[derive(Debug, Clone)]
pub struct OwnedTextSource {
    pub text: String,
    pub font: FontRequest,
    pub advance: f32,
    pub rtl: bool,
    pub decorations: Decorations,
    pub link: Option<String>,
    pub group: TextGroup,
}

/// Equality ignores [`OwnedTextSource::group`], for the reason given on
/// [`TextSource`]'s own impl: the id is scene-local, so comparing it
/// across two recordings reports a difference that is not one.
impl PartialEq for OwnedTextSource {
    fn eq(&self, other: &Self) -> bool {
        self.text == other.text
            && self.font == other.font
            && self.advance == other.advance
            && self.rtl == other.rtl
            && self.decorations == other.decorations
            && self.link == other.link
    }
}

/// Recording scene: appends every call to an op list.
///
/// Equality is op-for-op, which is what lets two scenes be compared as
/// *drawing* rather than as pixels — useful when the rasteriser is the
/// variable you want to hold still.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct RecordingScene {
    pub ops: Vec<Op>,
}

impl RecordingScene {
    /// Construct an empty recording scene.
    pub fn new() -> Self {
        Self::default()
    }

    /// The ops that draw something, skipping pick-scope bookkeeping.
    ///
    /// What a test asserting "here is what got drawn" wants: pushing scopes
    /// changes the op list without changing the picture, and an assertion
    /// about the picture should not have to know that.
    pub fn draw_ops(&self) -> impl Iterator<Item = &Op> {
        self.ops
            .iter()
            .filter(|op| !matches!(op, Op::PushPickScope { .. } | Op::PopPickScope))
    }

    /// The pick-scope stack in effect at `ops[i]`, outermost first.
    ///
    /// The natural way to assert scoping: draw into a recording, find the op
    /// you care about, and read the path it was drawn under. An unbalanced
    /// pop is ignored, matching what the index does with one.
    pub fn scope_at(&self, i: usize) -> Vec<&PickScope> {
        let mut stack: Vec<&PickScope> = Vec::new();
        for op in self.ops.iter().take(i) {
            match op {
                Op::PushPickScope { scope } => stack.push(scope),
                Op::PopPickScope => {
                    stack.pop();
                }
                _ => {}
            }
        }
        stack
    }

    /// Issue every recorded op against `scene`, in order.
    ///
    /// The inverse of recording. A backend whose rasteriser needs the
    /// frame's dimensions before it will accept draws records first and
    /// replays once the size is known; a backend that rasterises a second
    /// scene from the same draws (a pick pass) replays twice.
    pub fn replay(&self, scene: &mut dyn SceneBuilder) {
        for op in &self.ops {
            match op {
                Op::Fill {
                    rule,
                    transform,
                    brush,
                    brush_transform,
                    path,
                    pick_id,
                } => scene.fill(*rule, *transform, brush, *brush_transform, path, *pick_id),
                Op::Stroke {
                    stroke,
                    transform,
                    brush,
                    brush_transform,
                    path,
                    pick_id,
                } => scene.stroke(stroke, *transform, brush, *brush_transform, path, *pick_id),
                Op::DrawImage {
                    image,
                    transform,
                    sampling,
                    alpha,
                    pick_id,
                } => scene.draw_image(image, *transform, *sampling, *alpha, *pick_id),
                Op::DrawGlyphs(run) => {
                    // Borrowed from the owned form, and bound first so it
                    // outlives the `GlyphRun` that points into it.
                    let source = run.source.as_ref().map(|src| TextSource {
                        text: &src.text,
                        font: &src.font,
                        advance: src.advance,
                        rtl: src.rtl,
                        decorations: src.decorations,
                        link: src.link.as_deref(),
                        group: src.group,
                    });
                    scene.draw_glyphs(
                        &GlyphRun {
                            font: &run.font,
                            font_size: run.font_size,
                            transform: run.transform,
                            glyph_transform: run.glyph_transform,
                            brush: &run.brush,
                            brush_alpha: run.brush_alpha,
                            hint: run.hint,
                            glyphs: &run.glyphs,
                            normalized_coords: &run.normalized_coords,
                            style: run.style.as_ref(),
                            source,
                        },
                        run.pick_id,
                    )
                }
                Op::DrawMesh {
                    mesh,
                    transform,
                    pick_id,
                } => scene.draw_mesh(mesh, *transform, *pick_id),
                Op::PushLayer {
                    blend,
                    alpha,
                    transform,
                    clip,
                } => scene.push_layer(*blend, *alpha, *transform, clip),
                Op::PushFilterLayer {
                    filter,
                    transform,
                    clip,
                } => scene.push_filter_layer(*filter, *transform, clip),
                Op::PopLayer => scene.pop_layer(),
                Op::PushPickScope { scope } => scene.push_pick_scope(scope),
                Op::PopPickScope => scene.pop_pick_scope(),
            }
        }
    }
}

impl SceneBuilder for RecordingScene {
    fn clear(&mut self) {
        self.ops.clear();
    }

    fn fill(
        &mut self,
        rule: FillRule,
        transform: Affine,
        brush: &Brush,
        brush_transform: Option<Affine>,
        path: &Path,
        pick_id: PickId,
    ) {
        self.ops.push(Op::Fill {
            rule,
            transform,
            brush: brush.clone(),
            brush_transform,
            path: path.clone(),
            pick_id,
        });
    }

    fn stroke(
        &mut self,
        stroke: &Stroke,
        transform: Affine,
        brush: &Brush,
        brush_transform: Option<Affine>,
        path: &Path,
        pick_id: PickId,
    ) {
        self.ops.push(Op::Stroke {
            stroke: stroke.clone(),
            transform,
            brush: brush.clone(),
            brush_transform,
            path: path.clone(),
            pick_id,
        });
    }

    fn draw_image(
        &mut self,
        image: &Image,
        transform: Affine,
        sampling: Sampling,
        alpha: f32,
        pick_id: PickId,
    ) {
        self.ops.push(Op::DrawImage {
            image: image.clone(),
            transform,
            sampling,
            alpha,
            pick_id,
        });
    }

    fn draw_glyphs(&mut self, run: &GlyphRun<'_>, pick_id: PickId) {
        self.ops.push(Op::DrawGlyphs(OwnedGlyphRun {
            font: run.font.clone(),
            font_size: run.font_size,
            transform: run.transform,
            glyph_transform: run.glyph_transform,
            brush: run.brush.clone(),
            brush_alpha: run.brush_alpha,
            hint: run.hint,
            glyphs: run.glyphs.to_vec(),
            normalized_coords: run.normalized_coords.to_vec(),
            style: run.style.cloned(),
            source: run.source.map(|src| {
                Box::new(OwnedTextSource {
                    text: src.text.to_string(),
                    font: src.font.clone(),
                    advance: src.advance,
                    rtl: src.rtl,
                    decorations: src.decorations,
                    link: src.link.map(str::to_string),
                    group: src.group,
                })
            }),
            pick_id,
        }));
    }

    fn draw_mesh(&mut self, mesh: &Mesh, transform: Affine, pick_id: PickId) {
        self.ops.push(Op::DrawMesh {
            mesh: mesh.clone(),
            transform,
            pick_id,
        });
    }

    fn push_layer(&mut self, blend: BlendMode, alpha: f32, transform: Affine, clip: &Path) {
        self.ops.push(Op::PushLayer {
            blend,
            alpha,
            transform,
            clip: clip.clone(),
        });
    }

    fn push_filter_layer(&mut self, filter: crate::filter::Filter, transform: Affine, clip: &Path) {
        self.ops.push(Op::PushFilterLayer {
            filter,
            transform,
            clip: clip.clone(),
        });
    }

    fn pop_layer(&mut self) {
        self.ops.push(Op::PopLayer);
    }

    fn push_pick_scope(&mut self, scope: &PickScope) {
        self.ops.push(Op::PushPickScope {
            scope: scope.clone(),
        });
    }

    fn pop_pick_scope(&mut self) {
        self.ops.push(Op::PopPickScope);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blend::{Compose, Mix};
    use crate::brush::{Blob, ImageAlphaType, ImageFormat};
    use crate::color::Color;
    use crate::geometry::Point;
    use crate::mesh::Mesh;
    use crate::scene::{Font, Glyph, GlyphRun};

    fn solid(r: f32, g: f32, b: f32) -> Brush {
        Brush::Solid(Color::new([r, g, b, 1.0]))
    }

    /// A unit square, enough to tell one recorded path from another.
    fn square(side: f64) -> Path {
        let mut p = Path::new();
        p.move_to(Point::new(0.0, 0.0));
        p.line_to(Point::new(side, 0.0));
        p.line_to(Point::new(side, side));
        p.close_path();
        p
    }

    /// A 2×1 RGBA8 image — the payload is never decoded, only carried.
    fn test_image() -> Image {
        Image {
            data: Blob::from(vec![1u8, 2, 3, 4, 5, 6, 7, 8]),
            format: ImageFormat::Rgba8,
            alpha_type: ImageAlphaType::Alpha,
            width: 2,
            height: 1,
        }
    }

    #[test]
    fn records_fill_with_its_arguments_intact() {
        let mut scene = RecordingScene::new();
        let brush = solid(1.0, 0.0, 0.0);
        let path = square(3.0);
        scene.fill(
            FillRule::EvenOdd,
            Affine::translate((5.0, 6.0)),
            &brush,
            Some(Affine::scale(2.0)),
            &path,
            PickId::Id(11),
        );
        match &scene.ops[..] {
            [Op::Fill {
                rule,
                transform,
                brush: b,
                brush_transform,
                path: p,
                pick_id,
            }] => {
                assert_eq!(*rule, FillRule::EvenOdd);
                assert_eq!(*transform, Affine::translate((5.0, 6.0)));
                assert!(b.key_eq(&brush));
                assert_eq!(*brush_transform, Some(Affine::scale(2.0)));
                assert_eq!(p.elements(), path.elements());
                assert_eq!(*pick_id, PickId::Id(11));
            }
            other => panic!("expected a single Fill, got {other:?}"),
        }
    }

    #[test]
    fn records_stroke_with_its_pen_and_pick_id() {
        let mut scene = RecordingScene::new();
        let brush = solid(0.0, 0.0, 1.0);
        let path = square(4.0);
        let stroke = Stroke::new(2.5).with_caps(crate::stroke::Cap::Square);
        scene.stroke(
            &stroke,
            Affine::IDENTITY,
            &brush,
            None,
            &path,
            PickId::Block,
        );
        match &scene.ops[..] {
            [Op::Stroke {
                stroke: s,
                brush: b,
                brush_transform,
                path: p,
                pick_id,
                ..
            }] => {
                assert_eq!(s.width, 2.5);
                assert_eq!(s.start_cap, crate::stroke::Cap::Square);
                assert!(b.key_eq(&brush));
                assert!(brush_transform.is_none());
                assert_eq!(p.elements(), path.elements());
                assert_eq!(*pick_id, PickId::Block);
            }
            other => panic!("expected a single Stroke, got {other:?}"),
        }
    }

    #[test]
    fn records_draw_image_with_its_sampling_and_alpha() {
        let mut scene = RecordingScene::new();
        let image = test_image();
        scene.draw_image(
            &image,
            Affine::scale(3.0),
            Sampling::Nearest,
            0.25,
            PickId::Id(9),
        );
        match &scene.ops[..] {
            [Op::DrawImage {
                image: i,
                transform,
                sampling,
                alpha,
                pick_id,
            }] => {
                assert_eq!(i.width, 2);
                assert_eq!(i.height, 1);
                assert_eq!(i.data.as_ref(), image.data.as_ref());
                assert_eq!(*transform, Affine::scale(3.0));
                assert_eq!(*sampling, Sampling::Nearest);
                assert_eq!(*alpha, 0.25);
                assert_eq!(*pick_id, PickId::Id(9));
            }
            other => panic!("expected a single DrawImage, got {other:?}"),
        }
    }

    #[test]
    fn records_draw_glyphs_as_an_owned_run() {
        let font = Font::new(Blob::from(vec![0u8; 4]), 1);
        let brush = solid(0.0, 1.0, 0.0);
        let glyphs = [
            Glyph {
                id: 3,
                x: 0.0,
                y: 1.0,
            },
            Glyph {
                id: 4,
                x: 10.0,
                y: 1.0,
            },
        ];
        let stroke = Stroke::new(0.5);
        let run = GlyphRun {
            font: &font,
            font_size: 14.0,
            transform: Affine::translate((2.0, 3.0)),
            glyph_transform: Some(Affine::scale(0.5)),
            brush: &brush,
            brush_alpha: 0.75,
            hint: true,
            glyphs: &glyphs,
            normalized_coords: &[],
            style: Some(&stroke),
            source: None,
        };
        let mut scene = RecordingScene::new();
        scene.draw_glyphs(&run, PickId::Id(21));

        match &scene.ops[..] {
            [Op::DrawGlyphs(owned)] => {
                assert_eq!(owned.font_size, 14.0);
                assert_eq!(owned.transform, Affine::translate((2.0, 3.0)));
                assert_eq!(owned.glyph_transform, Some(Affine::scale(0.5)));
                assert!(owned.brush.key_eq(&brush));
                assert_eq!(owned.brush_alpha, 0.75);
                assert!(owned.hint);
                assert_eq!(owned.glyphs.len(), 2);
                assert_eq!(owned.glyphs[1].id, 4);
                assert_eq!(owned.glyphs[1].x, 10.0);
                assert_eq!(owned.style.as_ref().map(|s| s.width), Some(0.5));
                assert_eq!(owned.pick_id, PickId::Id(21));
            }
            other => panic!("expected a single DrawGlyphs, got {other:?}"),
        }
    }

    #[test]
    fn records_glyph_runs_that_fill_without_a_stroke_style() {
        let font = Font::new(Blob::from(vec![0u8; 4]), 0);
        let brush = solid(0.0, 0.0, 0.0);
        let run = GlyphRun {
            font: &font,
            font_size: 10.0,
            transform: Affine::IDENTITY,
            glyph_transform: None,
            brush: &brush,
            brush_alpha: 1.0,
            hint: false,
            glyphs: &[],
            normalized_coords: &[],
            style: None,
            source: None,
        };
        let mut scene = RecordingScene::new();
        scene.draw_glyphs(&run, PickId::Skip);
        match &scene.ops[..] {
            [Op::DrawGlyphs(owned)] => {
                assert!(owned.style.is_none());
                assert!(owned.glyphs.is_empty());
                assert_eq!(owned.pick_id, PickId::Skip);
            }
            other => panic!("expected a single DrawGlyphs, got {other:?}"),
        }
    }

    #[test]
    fn records_a_filter_layer_and_replays_it() {
        let mut scene = RecordingScene::new();
        let clip = square(20.0);
        let filter = crate::filter::Filter::Blur { std_dev: 2.5 };
        scene.push_filter_layer(filter, Affine::translate((4.0, 5.0)), &clip);
        scene.pop_layer();

        let mut out = RecordingScene::new();
        scene.replay(&mut out);
        assert_eq!(scene, out, "a filter layer round-trips through replay");
        match &out.ops[..] {
            [Op::PushFilterLayer {
                filter: f,
                transform,
                ..
            }, Op::PopLayer] => {
                assert_eq!(*f, filter);
                assert_eq!(*transform, Affine::translate((4.0, 5.0)));
            }
            other => panic!("expected PushFilterLayer + PopLayer, got {other:?}"),
        }
    }

    #[test]
    fn records_layer_pushes_and_pops_in_order() {
        let mut scene = RecordingScene::new();
        let clip = square(8.0);
        let blend = BlendMode::new(Mix::Multiply, Compose::SrcOver);
        scene.push_layer(blend, 0.5, Affine::translate((1.0, 2.0)), &clip);
        scene.pop_layer();
        match &scene.ops[..] {
            [Op::PushLayer {
                blend: b,
                alpha,
                transform,
                clip: c,
            }, Op::PopLayer] => {
                assert_eq!(*b, blend);
                assert_eq!(*alpha, 0.5);
                assert_eq!(*transform, Affine::translate((1.0, 2.0)));
                assert_eq!(c.elements(), clip.elements());
            }
            other => panic!("expected PushLayer then PopLayer, got {other:?}"),
        }
    }

    #[test]
    fn clear_drops_everything_recorded_so_far() {
        let mut scene = RecordingScene::new();
        let brush = solid(1.0, 1.0, 1.0);
        scene.fill(
            FillRule::NonZero,
            Affine::IDENTITY,
            &brush,
            None,
            &square(1.0),
            PickId::Skip,
        );
        scene.pop_layer();
        assert_eq!(scene.ops.len(), 2);
        scene.clear();
        assert!(scene.ops.is_empty());
        // Still usable for the next frame.
        scene.pop_layer();
        assert_eq!(scene.ops.len(), 1);
    }

    #[test]
    fn ops_accumulate_in_call_order() {
        let mut scene = RecordingScene::new();
        let brush = solid(1.0, 1.0, 1.0);
        scene.push_layer(BlendMode::NORMAL, 1.0, Affine::IDENTITY, &square(1.0));
        scene.fill(
            FillRule::NonZero,
            Affine::IDENTITY,
            &brush,
            None,
            &square(1.0),
            PickId::Skip,
        );
        scene.pop_layer();
        let kinds: Vec<&str> = scene
            .ops
            .iter()
            .map(|op| match op {
                Op::PushLayer { .. } => "push",
                Op::Fill { .. } => "fill",
                Op::PopLayer => "pop",
                _ => "other",
            })
            .collect();
        assert_eq!(kinds, ["push", "fill", "pop"]);
    }

    /// Two recordings of the same glyph run compare equal even when font
    /// resolution handed each one its own blob for the same file.
    ///
    /// This is what makes op-for-op comparison usable as a test oracle:
    /// without it, any scene containing text compares unequal to an
    /// identical scene whenever the font file happened to be loaded
    /// twice.
    #[test]
    fn identical_glyph_runs_compare_equal_across_separate_font_blobs() {
        let bytes = vec![0u8, 1, 2, 3];
        let brush = solid(0.0, 0.0, 0.0);
        let glyphs = [Glyph {
            id: 12,
            x: 1.5,
            y: 2.5,
        }];

        let record_with = |font: &Font| {
            let run = GlyphRun {
                font,
                font_size: 12.0,
                transform: Affine::IDENTITY,
                glyph_transform: None,
                brush: &brush,
                brush_alpha: 1.0,
                hint: false,
                glyphs: &glyphs,
                normalized_coords: &[],
                style: None,
                source: None,
            };
            let mut scene = RecordingScene::new();
            scene.draw_glyphs(&run, PickId::Skip);
            scene
        };

        let a = record_with(&Font::new(Blob::from(bytes.clone()), 0));
        let b = record_with(&Font::new(Blob::from(bytes), 0));
        assert_eq!(a, b);
    }

    /// The counterpart: a genuinely different face is still caught.
    #[test]
    fn glyph_runs_over_different_faces_are_not_equal() {
        let brush = solid(0.0, 0.0, 0.0);
        let glyphs = [Glyph {
            id: 12,
            x: 1.5,
            y: 2.5,
        }];

        let record_with = |font: &Font| {
            let run = GlyphRun {
                font,
                font_size: 12.0,
                transform: Affine::IDENTITY,
                glyph_transform: None,
                brush: &brush,
                brush_alpha: 1.0,
                hint: false,
                glyphs: &glyphs,
                normalized_coords: &[],
                style: None,
                source: None,
            };
            let mut scene = RecordingScene::new();
            scene.draw_glyphs(&run, PickId::Skip);
            scene
        };

        let a = record_with(&Font::new(Blob::from(vec![0u8, 1, 2, 3]), 0));
        let b = record_with(&Font::new(Blob::from(vec![9u8, 9, 9, 9]), 0));
        assert_ne!(a, b);
    }

    #[test]
    fn records_draw_mesh() {
        let mesh = Mesh::new(
            vec![
                Point::new(0.0, 0.0),
                Point::new(10.0, 0.0),
                Point::new(0.0, 10.0),
            ],
            vec![
                Color::new([1.0, 0.0, 0.0, 1.0]),
                Color::new([0.0, 1.0, 0.0, 1.0]),
                Color::new([0.0, 0.0, 1.0, 1.0]),
            ],
            vec![0, 1, 2],
        );
        let mut scene = RecordingScene::default();
        scene.draw_mesh(&mesh, Affine::IDENTITY, PickId::Id(42));
        assert_eq!(scene.ops.len(), 1);
        match &scene.ops[0] {
            Op::DrawMesh {
                mesh: m,
                transform,
                pick_id,
            } => {
                assert_eq!(m.vertex_count(), 3);
                assert_eq!(m.triangle_count(), 1);
                assert_eq!(*transform, Affine::IDENTITY);
                assert!(matches!(pick_id, PickId::Id(42)));
            }
            other => panic!("expected DrawMesh, got {other:?}"),
        }
    }
}
