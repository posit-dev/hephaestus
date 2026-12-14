//! Filter layers on the sparse-strips backend: drop shadows under two cards,
//! and a Gaussian blur softening a group of marks. Writes
//! `examples/filters.png` in the project root.
//!
//! Every other backend takes `push_filter_layer`'s default body and draws the
//! same scene without the effects, so this is also the degradation to
//! eyeball against.

use hephaestus::backend::hybrid::HybridRenderer;
use hephaestus::brush::Gradient;
use hephaestus::color::{rgb8, Color};
use hephaestus::image::PngCompression;
use hephaestus::{Affine, Brush, FillRule, Filter, PickId, Point, Rect, Renderer, SceneBuilder};
use kurbo::Shape;

/// A white rounded card floating over the background on a drop shadow.
fn card(scene: &mut impl SceneBuilder, rect: Rect) {
    let frame = Rect::new(0.0, 0.0, 640.0, 400.0).to_path(0.1);
    scene.push_filter_layer(
        Filter::DropShadow {
            dx: 6.0,
            dy: 10.0,
            std_dev: 8.0,
            color: rgb8(0, 0, 0),
        },
        Affine::IDENTITY,
        &frame,
    );
    let card: Brush = rgb8(255, 255, 255).into();
    scene.fill(
        FillRule::NonZero,
        Affine::IDENTITY,
        &card,
        None,
        &rect.to_rounded_rect(14.0).to_path(0.1),
        PickId::Skip,
    );
    scene.pop_layer();
}

/// A card with an inset look: an inner glow composed the way the
/// theme layer does it — stroke the outline, blur the stroke, clip
/// the result to the card. The outward half of the blur is cut, so
/// the color fades inward from the edge.
fn inset_card(scene: &mut impl SceneBuilder, rect: Rect) {
    let path = rect.to_rounded_rect(14.0).to_path(0.1);
    let card: Brush = rgb8(255, 255, 255).into();
    scene.fill(
        FillRule::NonZero,
        Affine::IDENTITY,
        &card,
        None,
        &path,
        PickId::Skip,
    );
    let glow: Brush = rgb8(150, 160, 180).into();
    let stroke = hephaestus::stroke::Stroke::new(8.0);
    scene.push_filter_layer(Filter::Blur { std_dev: 5.0 }, Affine::IDENTITY, &path);
    scene.stroke(&stroke, Affine::IDENTITY, &glow, None, &path, PickId::Skip);
    scene.pop_layer();
}

fn main() {
    let mut renderer = HybridRenderer::new().expect("hybrid renderer init");
    let (w, h) = (640u32, 560u32);

    {
        let scene = renderer.scene();

        card(scene, Rect::new(40.0, 50.0, 300.0, 350.0));
        card(scene, Rect::new(340.0, 50.0, 600.0, 350.0));
        inset_card(scene, Rect::new(190.0, 380.0, 450.0, 530.0));

        // Left card: a bar chart with crisp edges — the contrast the blur
        // on the right plays against.
        let bars = [
            (70.0, 200.0, rgb8(70, 130, 180)),
            (140.0, 120.0, rgb8(90, 160, 100)),
            (210.0, 240.0, rgb8(200, 120, 60)),
        ];
        for (x, top, color) in bars {
            let bar: Brush = color.into();
            scene.fill(
                FillRule::NonZero,
                Affine::IDENTITY,
                &bar,
                None,
                &Rect::new(x, top, x + 50.0, 310.0).to_path(0.1),
                PickId::Skip,
            );
        }

        // Right card: the same three hues as blurred dots — one filter
        // layer around the whole group, so overlapping glows blend into
        // each other rather than being blurred one dot at a time.
        let frame = Rect::new(0.0, 0.0, w as f64, h as f64).to_path(0.1);
        scene.push_filter_layer(Filter::Blur { std_dev: 6.0 }, Affine::IDENTITY, &frame);
        let dots = [
            (420.0, 150.0, rgb8(70, 130, 180)),
            (500.0, 220.0, rgb8(90, 160, 100)),
            (455.0, 280.0, rgb8(200, 120, 60)),
        ];
        for (x, y, color) in dots {
            let dot: Brush = color.into();
            scene.fill(
                FillRule::NonZero,
                Affine::IDENTITY,
                &dot,
                None,
                &kurbo::Circle::new(Point::new(x, y), 42.0).to_path(0.1),
                PickId::Skip,
            );
        }
        scene.pop_layer();

        // A gradient ring on the right card, sharp against the blur.
        let ring = kurbo::Circle::new(Point::new(530.0, 130.0), 40.0).to_path(0.1);
        let gradient = Gradient::new_linear(Point::new(490.0, 90.0), Point::new(570.0, 170.0))
            .with_stops([rgb8(240, 200, 60), rgb8(180, 60, 120)].as_slice());
        let grad: Brush = gradient.into();
        scene.fill(
            FillRule::NonZero,
            Affine::IDENTITY,
            &grad,
            None,
            &ring,
            PickId::Skip,
        );
    }

    let mut pixels = vec![0u8; (w * h * 4) as usize];
    let bg: Color = rgb8(235, 236, 240);
    renderer
        .render_to_buffer(w, h, bg, &mut pixels)
        .expect("render");

    let path = std::env::current_dir()
        .unwrap()
        .join("examples/filters.png");
    hephaestus::image::write_png(&path, w, h, &pixels, PngCompression::Balanced, None)
        .expect("write png");
    println!("wrote {}", path.display());
}
