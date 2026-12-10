//! Codec for the foundational vocabulary: colours, geometry, paths,
//! strokes, the style vocabulary shared by theme / text / scales, and
//! the `Value` / `DataColumn` data model.
//!
//! Everything here is plain data. The one recurring subtlety is `Arc`
//! interning — `Arc<str>` and `Arc<[LinetypeStep]>` round-trip by value
//! and lose their sharing, which costs only memory; `Arc<Geometry>`
//! additionally carries *identity* (`Value::key_eq` compares it with
//! `Arc::ptr_eq`), so geometry columns are interned by the sections that
//! own them rather than written inline here.

use std::sync::Arc;

use super::codec::impl_codec;
#[cfg(feature = "document-read")]
use super::codec::{Decode, Reader};
#[cfg(feature = "document-write")]
use super::codec::{Encode, Writer};
#[cfg(feature = "document-read")]
use super::DocumentError;
use crate::brush::{
    Brush, ColorSpaceTag, ColorStop, ColorStops, DynamicColor, Extend, FillPattern, Gradient,
    GradientKind, HueDirection, Image as ImageData, ImageAlphaType, ImageBrush, ImageFormat,
    ImageQuality, ImageSampler, InterpolationAlphaSpace, LinearGradientPosition, PatternElement,
    PatternPaint, RadialGradientPosition, SweepGradientPosition,
};
#[cfg(feature = "document-read")]
use crate::brush::{Flags, Missing};
use crate::color::{Color, ColorSpace};
use crate::geometry::{Affine, Point, Rect, Size, Vec2};
use crate::path::{Path, PathEl};
use crate::scales::geometry::{Geometry, Polygon};
use crate::scales::value::{DataColumn, Value};
use crate::stroke::{Cap, Join, Stroke};
use agalma::length::{Length, LengthAnchor, Margin, MarginPart};
use agalma::palette::{Palette, PalettePart, ThemeColor};
use agalma::style::{HAlign, LinetypeStep, VAlign};

// ─── Colour ──────────────────────────────────────────────────────────────────

// `Color` is a foreign type whose only field is its component array, so
// the four channels are the whole value.
#[cfg(feature = "document-write")]
impl Encode for Color {
    fn encode(&self, w: &mut Writer) {
        for c in self.components {
            w.f32(c);
        }
    }
}

#[cfg(feature = "document-read")]
impl Decode for Color {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DocumentError> {
        Ok(Color::new(<[f32; 4]>::decode(r)?))
    }
}

impl_codec! {
    enum ColorSpace {
        0 => Oklab,
        1 => Srgb,
    }

    record Palette { paper, ink, accent, named }
    record PalettePart { paper, ink, accent, named }

    enum ThemeColor {
        0 => Fixed(color),
        1 => Paper,
        2 => Ink,
        3 => Accent,
        4 => Mix(a, b, t, space),
        5 => Alpha(inner, alpha),
        6 => Named(name),
        7 => Contrast(a, b),
    }
}

// ─── Geometry ────────────────────────────────────────────────────────────────

impl_codec! {
    struct Point { x, y }
    struct Vec2 { x, y }
    struct Size { width, height }
    struct Rect { x0, y0, x1, y1 }

    enum PathEl {
        0 => MoveTo(p),
        1 => LineTo(p),
        2 => QuadTo(p1, p2),
        3 => CurveTo(p1, p2, p3),
        4 => ClosePath,
    }
}

// `Path` wraps a `Vec<PathEl>` but exposes it only as a slice plus
// `push`, so it's rebuilt element by element.
#[cfg(feature = "document-write")]
impl Encode for Path {
    fn encode(&self, w: &mut Writer) {
        self.elements().encode(w);
    }
}

#[cfg(feature = "document-read")]
impl Decode for Path {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DocumentError> {
        Ok(Path::from_vec(Vec::<PathEl>::decode(r)?))
    }
}

impl_codec! {
    enum Geometry {
        0 => Empty,
        1 => Point(c),
        2 => MultiPoint(cs),
        3 => LineString(cs),
        4 => MultiLineString(css),
        5 => Polygon(p),
        6 => MultiPolygon(ps),
        7 => GeometryCollection(gs),
    }

    struct Polygon { exterior, interiors }
}

// ─── Strokes ─────────────────────────────────────────────────────────────────

impl_codec! {
    enum Cap {
        0 => Butt,
        1 => Square,
        2 => Round,
    }

    enum Join {
        0 => Bevel,
        1 => Miter,
        2 => Round,
    }
}

// `Stroke`'s dash pattern is a `SmallVec`, which the codec has no impl
// for; going through the slice keeps the spill threshold an
// implementation detail of kurbo.
#[cfg(feature = "document-write")]
impl Encode for Stroke {
    fn encode(&self, w: &mut Writer) {
        self.width.encode(w);
        self.join.encode(w);
        self.miter_limit.encode(w);
        self.start_cap.encode(w);
        self.end_cap.encode(w);
        self.dash_pattern.as_slice().encode(w);
        self.dash_offset.encode(w);
    }
}

#[cfg(feature = "document-read")]
impl Decode for Stroke {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DocumentError> {
        let width = f64::decode(r)?;
        let join = Join::decode(r)?;
        let miter_limit = f64::decode(r)?;
        let start_cap = Cap::decode(r)?;
        let end_cap = Cap::decode(r)?;
        let dash_pattern = Vec::<f64>::decode(r)?;
        let dash_offset = f64::decode(r)?;
        Ok(Stroke {
            width,
            join,
            miter_limit,
            start_cap,
            end_cap,
            dash_pattern: dash_pattern.into_iter().collect(),
            dash_offset,
        })
    }
}

// ─── Style vocabulary ────────────────────────────────────────────────────────

impl_codec! {
    enum LengthAnchor {
        0 => TextSize,
        1 => TextLineheight,
        2 => LineWidth,
    }

    enum Length {
        0 => Abs(pt),
        1 => Rel(factor),
        2 => Anchored(anchor, factor),
    }

    struct Margin { top, right, bottom, left }
    struct MarginPart { top, right, bottom, left }

    enum LinetypeStep {
        0 => Dash(pt),
        1 => Marker(name),
        2 => Gap(pt),
    }

    enum HAlign {
        0 => Start,
        1 => Center,
        2 => End,
        3 => Justify,
    }

    enum VAlign {
        0 => Top,
        1 => Middle,
        2 => Baseline,
        3 => Bottom,
    }
}

// ─── Brushes ─────────────────────────────────────────────────────────────────
//
// peniko's brush vocabulary, encoded field by field. The only bulk
// payload is an image's pixels, which go through `bytes` for the same
// reason `ImageEntry` does: the blanket `Vec<T>` impl varints every
// byte.
//
// The `ColorSpaceTag` order is the document's own, fixed here; the
// upstream discriminants have gaps and may grow, neither of which a
// wire format inherits.

impl_codec! {
    enum Extend {
        0 => Pad,
        1 => Repeat,
        2 => Reflect,
    }

    enum InterpolationAlphaSpace {
        0 => Premultiplied,
        1 => Unpremultiplied,
    }

    enum ImageAlphaType {
        0 => Alpha,
        1 => AlphaPremultiplied,
    }

    enum ImageQuality {
        0 => Low,
        1 => Medium,
        2 => High,
    }

    struct ColorStop { offset, color }

    struct LinearGradientPosition { start, end }
    struct RadialGradientPosition { start_center, start_radius, end_center, end_radius }
    struct SweepGradientPosition { center, start_angle, end_angle }

    enum GradientKind {
        0 => Linear(pos),
        1 => Radial(pos),
        2 => Sweep(pos),
    }

    record Gradient { kind, extend, interpolation_cs, hue_direction, interpolation_alpha_space, stops }

    struct ImageSampler { x_extend, y_extend, quality, alpha }
    struct ImageBrush { image, sampler }

    enum Brush {
        0 => Solid(c),
        1 => Gradient(g),
        2 => Image(i),
        3 => Pattern(p),
    }

    enum PatternPaint {
        0 => Foreground,
        1 => Background,
        2 => Fixed(b),
    }

    struct FillPattern { elements, tile_rect, spacing, transform }
}

// `Affine` has no field accessors, so it goes as its six coefficients.
#[cfg(feature = "document-write")]
impl Encode for Affine {
    fn encode(&self, w: &mut Writer) {
        for c in self.as_coeffs() {
            c.encode(w);
        }
    }
}

#[cfg(feature = "document-read")]
impl Decode for Affine {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DocumentError> {
        let mut coeffs = [0.0; 6];
        for c in &mut coeffs {
            *c = f64::decode(r)?;
        }
        Ok(Affine::new(coeffs))
    }
}

// The macro's enum form takes tuple variants only; `PatternElement`'s
// struct variants are written by hand. A stroke rides as its two fields
// because the codec has no tuple impl, and `Box` is skipped for the same
// reason `Stroke`'s SmallVec is: the container is an implementation
// detail.
#[cfg(feature = "document-write")]
impl Encode for PatternElement {
    fn encode(&self, w: &mut Writer) {
        match self {
            PatternElement::Path { path, fill, stroke } => {
                w.varint(0);
                path.encode(w);
                fill.encode(w);
                stroke.is_some().encode(w);
                if let Some(s) = stroke {
                    s.0.encode(w);
                    s.1.encode(w);
                }
            }
            PatternElement::Shape {
                name,
                at,
                size,
                paint,
            } => {
                w.varint(1);
                name.encode(w);
                at.encode(w);
                size.encode(w);
                paint.encode(w);
            }
            PatternElement::Text {
                content,
                at,
                size,
                family,
                paint,
            } => {
                w.varint(2);
                content.encode(w);
                at.encode(w);
                size.encode(w);
                family.encode(w);
                paint.encode(w);
            }
        }
    }
}

#[cfg(feature = "document-read")]
impl Decode for PatternElement {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DocumentError> {
        let offset = r.pos();
        Ok(match r.varint()? {
            0 => {
                let path = Path::decode(r)?;
                let fill = Option::<PatternPaint>::decode(r)?;
                let stroke = if bool::decode(r)? {
                    Some(Box::new((Stroke::decode(r)?, PatternPaint::decode(r)?)))
                } else {
                    None
                };
                PatternElement::Path { path, fill, stroke }
            }
            1 => PatternElement::Shape {
                name: Arc::<str>::decode(r)?,
                at: Point::decode(r)?,
                size: f64::decode(r)?,
                paint: PatternPaint::decode(r)?,
            },
            2 => PatternElement::Text {
                content: Arc::<str>::decode(r)?,
                at: Point::decode(r)?,
                size: f64::decode(r)?,
                family: Option::<Arc<str>>::decode(r)?,
                paint: PatternPaint::decode(r)?,
            },
            tag => {
                return Err(DocumentError::BadDiscriminant {
                    type_name: "PatternElement",
                    tag,
                    offset,
                })
            }
        })
    }
}

// A pattern inside a brush round-trips by value, like `Arc<[LinetypeStep]>`:
// the brush itself is interned, so two rows sharing a pattern still write
// it once — what is lost is only the pointer identity of the `Arc`.
#[cfg(feature = "document-write")]
impl Encode for Arc<FillPattern> {
    fn encode(&self, w: &mut Writer) {
        (**self).encode(w);
    }
}

#[cfg(feature = "document-read")]
impl Decode for Arc<FillPattern> {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DocumentError> {
        Ok(Arc::new(FillPattern::decode(r)?))
    }
}

// `ColorSpaceTag`, `HueDirection` and `ImageFormat` are
// `#[non_exhaustive]` upstream, which the macro's exhaustiveness check
// cannot see past — so they are written by hand. The tag order is the
// document's own, fixed here; a variant upstream adds later degrades
// to the default rather than failing, since `Encode` has no error
// channel.
#[cfg(feature = "document-write")]
impl Encode for ColorSpaceTag {
    fn encode(&self, w: &mut Writer) {
        w.varint(match self {
            ColorSpaceTag::Srgb => 0,
            ColorSpaceTag::LinearSrgb => 1,
            ColorSpaceTag::Lab => 2,
            ColorSpaceTag::Lch => 3,
            ColorSpaceTag::Hsl => 4,
            ColorSpaceTag::Hwb => 5,
            ColorSpaceTag::Oklab => 6,
            ColorSpaceTag::Oklch => 7,
            ColorSpaceTag::DisplayP3 => 8,
            ColorSpaceTag::A98Rgb => 9,
            ColorSpaceTag::ProphotoRgb => 10,
            ColorSpaceTag::Rec2020 => 11,
            ColorSpaceTag::AcesCg => 12,
            ColorSpaceTag::XyzD50 => 13,
            ColorSpaceTag::XyzD65 => 14,
            ColorSpaceTag::Aces2065_1 => 15,
            _ => 0,
        });
    }
}

#[cfg(feature = "document-read")]
impl Decode for ColorSpaceTag {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DocumentError> {
        Ok(match r.varint()? {
            0 => ColorSpaceTag::Srgb,
            1 => ColorSpaceTag::LinearSrgb,
            2 => ColorSpaceTag::Lab,
            3 => ColorSpaceTag::Lch,
            4 => ColorSpaceTag::Hsl,
            5 => ColorSpaceTag::Hwb,
            6 => ColorSpaceTag::Oklab,
            7 => ColorSpaceTag::Oklch,
            8 => ColorSpaceTag::DisplayP3,
            9 => ColorSpaceTag::A98Rgb,
            10 => ColorSpaceTag::ProphotoRgb,
            11 => ColorSpaceTag::Rec2020,
            12 => ColorSpaceTag::AcesCg,
            13 => ColorSpaceTag::XyzD50,
            14 => ColorSpaceTag::XyzD65,
            15 => ColorSpaceTag::Aces2065_1,
            tag => {
                return Err(DocumentError::Invalid {
                    what: "color space tag",
                    why: format!("unknown tag {tag}"),
                })
            }
        })
    }
}

#[cfg(feature = "document-write")]
impl Encode for HueDirection {
    fn encode(&self, w: &mut Writer) {
        w.varint(match self {
            HueDirection::Shorter => 0,
            HueDirection::Longer => 1,
            HueDirection::Increasing => 2,
            HueDirection::Decreasing => 3,
            _ => 0,
        });
    }
}

#[cfg(feature = "document-read")]
impl Decode for HueDirection {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DocumentError> {
        Ok(match r.varint()? {
            0 => HueDirection::Shorter,
            1 => HueDirection::Longer,
            2 => HueDirection::Increasing,
            3 => HueDirection::Decreasing,
            tag => {
                return Err(DocumentError::Invalid {
                    what: "hue direction",
                    why: format!("unknown tag {tag}"),
                })
            }
        })
    }
}

#[cfg(feature = "document-write")]
impl Encode for ImageFormat {
    fn encode(&self, w: &mut Writer) {
        w.varint(match self {
            ImageFormat::Rgba8 => 0,
            ImageFormat::Bgra8 => 1,
            _ => 0,
        });
    }
}

#[cfg(feature = "document-read")]
impl Decode for ImageFormat {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DocumentError> {
        Ok(match r.varint()? {
            0 => ImageFormat::Rgba8,
            1 => ImageFormat::Bgra8,
            tag => {
                return Err(DocumentError::Invalid {
                    what: "image format",
                    why: format!("unknown tag {tag}"),
                })
            }
        })
    }
}

// `DynamicColor`'s flags are opaque: the public surface is a
// missing-component set plus an optional CSS color name. The name is
// provenance for CSS serialization, which a plot document has no use
// for — the components already carry the resolved value — so what
// round-trips is the missing set, as a four-bit mask.
#[cfg(feature = "document-write")]
impl Encode for DynamicColor {
    fn encode(&self, w: &mut Writer) {
        self.cs.encode(w);
        for c in self.components {
            w.f32(c);
        }
        let missing = self.flags.missing();
        let mut mask = 0u64;
        for ix in 0..4 {
            if missing.contains(ix) {
                mask |= 1 << ix;
            }
        }
        w.varint(mask);
    }
}

#[cfg(feature = "document-read")]
impl Decode for DynamicColor {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DocumentError> {
        let cs = ColorSpaceTag::decode(r)?;
        let components = <[f32; 4]>::decode(r)?;
        let mask = r.varint()?;
        let mut missing = Missing::EMPTY;
        for ix in 0..4 {
            if mask & (1 << ix) != 0 {
                missing.insert(ix);
            }
        }
        Ok(DynamicColor {
            cs,
            flags: Flags::from_missing(missing),
            components,
        })
    }
}

// `ColorStops` is a `SmallVec` wrapper with no constructor from a
// `Vec`, so it cannot go through the macro's struct form.
#[cfg(feature = "document-write")]
impl Encode for ColorStops {
    fn encode(&self, w: &mut Writer) {
        self.as_slice().encode(w);
    }
}

#[cfg(feature = "document-read")]
impl Decode for ColorStops {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DocumentError> {
        let stops = Vec::<ColorStop>::decode(r)?;
        Ok(ColorStops::from(stops.as_slice()))
    }
}

// Hand-written rather than through `impl_codec!` for the reason
// `ImageEntry` is: the blanket `Vec<T>` impl varints every byte, and
// pixels are exactly the bulk case.
#[cfg(feature = "document-write")]
impl Encode for ImageData {
    fn encode(&self, w: &mut Writer) {
        self.format.encode(w);
        self.alpha_type.encode(w);
        self.width.encode(w);
        self.height.encode(w);
        w.bytes(self.data.as_ref());
    }
}

#[cfg(feature = "document-read")]
impl Decode for ImageData {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DocumentError> {
        Ok(ImageData {
            format: Decode::decode(r)?,
            alpha_type: Decode::decode(r)?,
            width: Decode::decode(r)?,
            height: Decode::decode(r)?,
            data: crate::brush::Blob::from(r.bytes()?.to_vec()),
        })
    }
}

// A brush is interned like a geometry rather than written inline: a
// `RawData` fill column of five thousand rows naming one pattern is
// one table entry plus a varint per row, and the reader hands every
// row the *same* `Arc` — so a backend's texture cache sees one blob,
// not five thousand. Keyed on content rather than pointer because
// `Value::Brush`'s own `key_eq` is content equality; the document
// reproduces the dedup the live comparison would report.
#[cfg(feature = "document-write")]
impl Encode for Arc<Brush> {
    fn encode(&self, w: &mut Writer) {
        let index = w.tables().brush(self);
        w.varint(u64::from(index));
    }
}

#[cfg(feature = "document-read")]
impl Decode for Arc<Brush> {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DocumentError> {
        let index = u32::decode(r)?;
        r.tables().brush(index).ok_or(DocumentError::Invalid {
            what: "brush reference",
            why: format!("index {index} is past the end of the brush table"),
        })
    }
}

// ─── Data model ──────────────────────────────────────────────────────────────

impl_codec! {
    enum Value {
        0 => Null,
        1 => Number(n),
        2 => String(s),
        3 => Bool(b),
        4 => Color(c),
        5 => Date(days),
        6 => DateTime(micros),
        7 => Time(nanos),
        8 => Duration(micros),
        9 => Linetype(steps),
        10 => Geometry(g),
        11 => Relative(f),
        12 => Brush(b),
        13 => Contrast(pair),
    }

    enum DataColumn {
        0 => F64(v),
        1 => F32(v),
        2 => I32(v),
        3 => I64(v),
        4 => Bool(v),
        5 => String(v),
        6 => Color(v),
        7 => Date(v),
        8 => DateTime(v),
        9 => Time(v),
        10 => Duration(v),
        11 => Linetype(v),
        12 => Geometry(v),
        13 => Relative(v),
        14 => Brush(v),
    }
}

// ─── Shared strings ──────────────────────────────────────────────────────────

// `Arc<str>` is interned by content. Unlike `String`, which is written
// inline because titles and labels are mostly distinct, an `Arc<str>`
// tends to arrive in a repeating column — a grouping key, a marker name
// per row — where one entry plus a varint per use beats one copy per
// use. Interning also hands every use one allocation back, restoring
// the sharing the source column had.
#[cfg(feature = "document-write")]
impl Encode for Arc<str> {
    fn encode(&self, w: &mut Writer) {
        let index = w.tables().string(self);
        w.varint(u64::from(index));
    }
}

#[cfg(feature = "document-read")]
impl Decode for Arc<str> {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DocumentError> {
        let index = u32::decode(r)?;
        r.tables().string(index).ok_or(DocumentError::Invalid {
            what: "string reference",
            why: format!("index {index} is past the end of the string table"),
        })
    }
}

// A contrast pair is written inline: it shows up in raw constants,
// one per channel at most, so there is no sharing to restore.
#[cfg(feature = "document-write")]
impl Encode for Arc<(Color, Color)> {
    fn encode(&self, w: &mut Writer) {
        self.0.encode(w);
        self.1.encode(w);
    }
}

#[cfg(feature = "document-read")]
impl Decode for Arc<(Color, Color)> {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DocumentError> {
        Ok(Arc::new((Color::decode(r)?, Color::decode(r)?)))
    }
}

// ─── Shared geometry ─────────────────────────────────────────────────────────

// There is deliberately no blanket `impl Encode for Arc<T>`. Whether a
// shared value should be written inline or interned is a decision per
// type, not a property of `Arc`, and the two differ in kind:
// `Arc<str>` and `Arc<[LinetypeStep]>` are values whose sharing saves
// only memory, while `Arc<Geometry>` and `Arc<RichTextStyleSheet>`
// carry *identity* that live code compares by pointer. Leaving the
// blanket impl out forces each new shared type to say which it is.

#[cfg(feature = "document-write")]
impl Encode for Arc<Geometry> {
    fn encode(&self, w: &mut Writer) {
        let index = w.tables().geometry(self);
        w.varint(u64::from(index));
    }
}

#[cfg(feature = "document-read")]
impl Decode for Arc<Geometry> {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DocumentError> {
        let index = u32::decode(r)?;
        r.tables().geometry(index).ok_or(DocumentError::Invalid {
            what: "geometry reference",
            why: format!("index {index} is past the end of the geometry table"),
        })
    }
}

#[cfg(all(test, feature = "document-read", feature = "document-write"))]
mod tests {
    use super::super::codec::test_support::{assert_roundtrip, roundtrip};
    use super::*;
    use crate::color::rgba;

    #[test]
    fn colors_round_trip_with_every_channel_intact() {
        let c = rgba(0.1, 0.25, 0.75, 0.5);
        assert_eq!(roundtrip(&c).components, c.components);
    }

    #[test]
    fn color_spaces_round_trip() {
        assert_roundtrip(ColorSpace::Oklab);
        assert_roundtrip(ColorSpace::Srgb);
    }

    #[test]
    fn palettes_round_trip() {
        assert_roundtrip(Palette::new(
            rgba(1.0, 1.0, 1.0, 1.0),
            rgba(0.0, 0.0, 0.0, 1.0),
            rgba(0.2, 0.4, 0.8, 1.0),
        ));
    }

    /// `ThemeColor` nests through `Box`, so a deep tree is the case that
    /// proves the recursion rather than just the leaves.
    #[test]
    fn nested_theme_colors_round_trip() {
        assert_roundtrip(ThemeColor::Alpha(
            Box::new(ThemeColor::Mix(
                Box::new(ThemeColor::Paper),
                Box::new(ThemeColor::Fixed(rgba(1.0, 0.0, 0.0, 1.0))),
                0.25,
                ColorSpace::Srgb,
            )),
            0.5,
        ));
        for c in [ThemeColor::Paper, ThemeColor::Ink, ThemeColor::Accent] {
            assert_roundtrip(c);
        }
        assert_roundtrip(ThemeColor::named("panel"));
        assert_roundtrip(ThemeColor::contrast(ThemeColor::Ink, ThemeColor::Paper));
        assert_roundtrip(ThemeColor::contrast(
            ThemeColor::named("grey30"),
            ThemeColor::alpha(ThemeColor::Paper, 0.9),
        ));
    }

    #[test]
    fn geometry_primitives_round_trip() {
        assert_roundtrip(Point::new(1.5, -2.5));
        assert_roundtrip(Vec2::new(3.0, 4.0));
        assert_roundtrip(Size::new(10.0, 20.0));
        assert_roundtrip(Rect::new(0.0, 1.0, 2.0, 3.0));
    }

    /// Every `PathEl` variant, in one path, so the element tags are
    /// checked together rather than one at a time.
    #[test]
    fn paths_round_trip_every_element_kind() {
        let mut p = Path::new();
        p.move_to(Point::new(0.0, 0.0));
        p.line_to(Point::new(1.0, 0.0));
        p.quad_to(Point::new(2.0, 1.0), Point::new(3.0, 0.0));
        p.curve_to(
            Point::new(4.0, 1.0),
            Point::new(5.0, -1.0),
            Point::new(6.0, 0.0),
        );
        p.close_path();
        assert_eq!(roundtrip(&p).elements(), p.elements());
    }

    #[test]
    fn an_empty_path_round_trips() {
        let p = Path::new();
        assert!(roundtrip(&p).elements().is_empty());
    }

    #[test]
    fn spatial_geometry_round_trips_through_every_variant() {
        let poly = Polygon {
            exterior: vec![(0.0, 0.0), (1.0, 0.0), (1.0, 1.0)],
            interiors: vec![vec![(0.2, 0.2), (0.4, 0.2), (0.4, 0.4)]],
        };
        for g in [
            Geometry::Empty,
            Geometry::Point((1.0, 2.0)),
            Geometry::MultiPoint(vec![(0.0, 0.0), (1.0, 1.0)]),
            Geometry::LineString(vec![(0.0, 0.0), (1.0, 1.0)]),
            Geometry::MultiLineString(vec![vec![(0.0, 0.0)], vec![(1.0, 1.0)]]),
            Geometry::Polygon(poly.clone()),
            Geometry::MultiPolygon(vec![poly.clone()]),
            Geometry::GeometryCollection(vec![
                Geometry::Point((3.0, 4.0)),
                Geometry::Polygon(poly),
            ]),
        ] {
            assert_roundtrip(g);
        }
    }

    #[test]
    fn strokes_round_trip_including_their_dash_pattern() {
        let s = Stroke::new(2.5)
            .with_caps(Cap::Square)
            .with_join(Join::Bevel)
            .with_dashes(1.5, [4.0, 2.0, 1.0, 2.0]);
        let out = roundtrip(&s);
        assert_eq!(out.width, s.width);
        assert_eq!(out.join, s.join);
        assert_eq!(out.miter_limit, s.miter_limit);
        assert_eq!(out.start_cap, s.start_cap);
        assert_eq!(out.end_cap, s.end_cap);
        assert_eq!(out.dash_offset, s.dash_offset);
        assert_eq!(out.dash_pattern.as_slice(), [4.0, 2.0, 1.0, 2.0].as_slice());
    }

    /// A dash pattern longer than the `SmallVec` inline capacity forces
    /// the heap-spilled path, which is the one a plain `Vec` round-trip
    /// could get wrong.
    #[test]
    fn a_long_dash_pattern_round_trips() {
        let dashes: Vec<f64> = (1..=9).map(f64::from).collect();
        let s = Stroke::new(1.0).with_dashes(0.0, dashes.clone());
        assert_eq!(roundtrip(&s).dash_pattern.as_slice(), dashes.as_slice());
    }

    #[test]
    fn style_vocabulary_round_trips() {
        assert_roundtrip(Length::Abs(12.0));
        assert_roundtrip(Length::Rel(1.5));
        assert_roundtrip(Length::Anchored(
            agalma::length::LengthAnchor::TextLineheight,
            0.5,
        ));
        assert_roundtrip(Margin {
            top: Length::Abs(1.0),
            right: Length::Rel(2.0),
            bottom: Length::Abs(3.0),
            left: Length::Rel(4.0),
        });
        assert_roundtrip(LinetypeStep::Dash(4.0));
        assert_roundtrip(LinetypeStep::Gap(2.0));
        assert_roundtrip(LinetypeStep::Marker(Arc::from("circle")));
        for h in [HAlign::Start, HAlign::Center, HAlign::End, HAlign::Justify] {
            assert_roundtrip(h);
        }
        for v in [
            VAlign::Top,
            VAlign::Middle,
            VAlign::Baseline,
            VAlign::Bottom,
        ] {
            assert_roundtrip(v);
        }
    }

    #[test]
    fn linetype_patterns_round_trip_as_shared_slices() {
        let p: Arc<[LinetypeStep]> = crate::linetype::dashdot();
        assert_eq!(roundtrip(&p).as_ref(), p.as_ref());
    }

    /// `Value` has no `PartialEq`, so each variant is checked through
    /// the key-equality the diff path actually uses.
    #[test]
    fn values_round_trip_through_every_variant() {
        let cases = [
            Value::Null,
            Value::Number(1.5),
            Value::String(Arc::from("abc")),
            Value::Bool(true),
            Value::Color(rgba(0.1, 0.2, 0.3, 0.4)),
            Value::Date(19_000),
            Value::DateTime(1_700_000_000_000_000),
            Value::Time(3_600_000_000_000),
            Value::Duration(-5_000_000),
            Value::Relative(0.8),
            Value::contrast(rgba(0.0, 0.0, 0.0, 1.0), rgba(1.0, 1.0, 1.0, 1.0)),
        ];
        for v in cases {
            assert!(
                roundtrip(&v).key_eq(&v),
                "{v:?} did not survive the round trip"
            );
        }
    }

    /// Geometry is interned, so the sharing a plot had survives: two
    /// values built from one `Arc` come back sharing one `Arc`, and
    /// therefore still compare equal under the pointer-based
    /// `Value::key_eq` the diff path uses.
    #[test]
    fn shared_geometry_is_still_shared_after_a_round_trip() {
        let shared = Arc::new(Geometry::Point((1.0, 2.0)));
        let pair = vec![
            Value::Geometry(shared.clone()),
            Value::Geometry(shared.clone()),
        ];
        let out = roundtrip(&pair);
        assert!(
            out[0].key_eq(&out[1]),
            "interning should give both references one allocation"
        );
        match &out[0] {
            Value::Geometry(g) => assert_eq!(g.as_ref(), shared.as_ref()),
            other => panic!("expected a geometry value, got {other:?}"),
        }
    }

    /// Distinct geometries stay distinct — interning keys on the `Arc`,
    /// so it must not fold two separate allocations together even when
    /// their coordinates match.
    #[test]
    fn separately_allocated_geometries_stay_distinct() {
        let a = Arc::new(Geometry::Point((1.0, 2.0)));
        let b = Arc::new(Geometry::Point((1.0, 2.0)));
        let pair = vec![Value::Geometry(a), Value::Geometry(b)];
        let out = roundtrip(&pair);
        assert!(!out[0].key_eq(&out[1]));
    }

    /// An index the table can't satisfy is a corrupt document, not a
    /// silently missing geometry.
    #[test]
    fn a_geometry_index_past_the_table_is_rejected() {
        let mut w = Writer::new();
        w.varint(7);
        let bytes = w.finish();
        let mut r = Reader::new(&bytes);
        assert!(matches!(
            Arc::<Geometry>::decode(&mut r),
            Err(DocumentError::Invalid {
                what: "geometry reference",
                ..
            })
        ));
    }

    #[test]
    fn data_columns_round_trip_with_their_width_preserved() {
        let cases = [
            DataColumn::F64(vec![1.0, 2.0]),
            DataColumn::F32(vec![1.0, 2.0]),
            DataColumn::I32(vec![-1, 2]),
            DataColumn::I64(vec![-1, 2]),
            DataColumn::Bool(vec![true, false]),
            DataColumn::String(vec![Arc::from("a"), Arc::from("b")]),
            DataColumn::Color(vec![rgba(0.0, 0.0, 0.0, 1.0)]),
            DataColumn::Date(vec![1, 2]),
            DataColumn::DateTime(vec![1, 2]),
            DataColumn::Time(vec![1, 2]),
            DataColumn::Duration(vec![1, -2]),
            DataColumn::Linetype(vec![crate::linetype::dashed()]),
            DataColumn::Geometry(vec![Arc::new(Geometry::Point((0.0, 0.0)))]),
        ];
        for col in cases {
            let out = roundtrip(&col);
            assert_eq!(
                std::mem::discriminant(&out),
                std::mem::discriminant(&col),
                "column width changed for {col:?}"
            );
            assert_eq!(out.len(), col.len());
        }
    }

    /// A tag no variant claims is a corrupt document, not a newer one,
    /// and the error says which type failed to resolve it.
    #[test]
    fn an_unknown_discriminant_names_the_type_that_rejected_it() {
        let mut w = Writer::new();
        w.varint(200);
        let bytes = w.finish();
        let mut r = Reader::new(&bytes);
        match ThemeColor::decode(&mut r) {
            Err(DocumentError::BadDiscriminant {
                type_name,
                tag,
                offset,
            }) => {
                assert_eq!(type_name, "ThemeColor");
                assert_eq!(tag, 200);
                assert_eq!(offset, 0);
            }
            other => panic!("expected a discriminant error, got {other:?}"),
        }
    }

    // ─── Brushes ─────────────────────────────────────────────────────────

    #[test]
    fn a_solid_brush_round_trips() {
        let b = Brush::Solid(rgba(0.25, 0.5, 0.75, 0.5));
        let out = roundtrip(&b);
        assert!(crate::scales::value::brush_key_eq(&b, &out));
    }

    #[test]
    fn a_gradient_brush_round_trips_with_kind_stops_and_extend() {
        let g = Gradient::new_linear((0.0, 0.0), (10.0, 0.0))
            .with_stops([Color::BLACK, rgba(1.0, 0.0, 0.0, 0.5)])
            .with_extend(Extend::Reflect);
        let b = Brush::Gradient(g);
        let out = roundtrip(&b);
        assert!(crate::scales::value::brush_key_eq(&b, &out));

        let radial = Brush::Gradient(
            Gradient::new_two_point_radial((5.0, 5.0), 2.0, (5.0, 5.0), 10.0)
                .with_stops([Color::BLACK, Color::WHITE]),
        );
        let out = roundtrip(&radial);
        assert!(crate::scales::value::brush_key_eq(&radial, &out));
    }

    #[test]
    fn an_image_brush_round_trips_with_its_pixels_intact() {
        let pixels = vec![255u8, 0, 0, 255, 0, 0, 255, 128];
        let b = Brush::Image(
            ImageBrush::new(ImageData {
                data: crate::brush::Blob::from(pixels.clone()),
                format: ImageFormat::Bgra8,
                alpha_type: ImageAlphaType::AlphaPremultiplied,
                width: 2,
                height: 1,
            })
            .with_x_extend(Extend::Repeat)
            .with_quality(ImageQuality::Low)
            .with_alpha(0.75),
        );
        let out = roundtrip(&b);
        let Brush::Image(i) = &out else {
            panic!("expected an image brush, got {out:?}")
        };
        assert_eq!(i.image.data.as_ref(), pixels.as_slice());
        assert_eq!(i.image.format, ImageFormat::Bgra8);
        assert_eq!(i.image.alpha_type, ImageAlphaType::AlphaPremultiplied);
        assert_eq!((i.image.width, i.image.height), (2, 1));
        assert_eq!(i.sampler.x_extend, Extend::Repeat);
        assert_eq!(i.sampler.y_extend, Extend::Pad);
        assert_eq!(i.sampler.quality, ImageQuality::Low);
        assert_eq!(i.sampler.alpha, 0.75);
    }

    #[test]
    fn a_pattern_brush_round_trips_with_its_tile_intact() {
        use crate::brush::{FillPattern, PatternElement};
        let mut path = Path::new();
        path.move_to((0.0, 0.0));
        path.line_to((1.0, 0.0));
        // Nest a pattern inside an element's paint, so the test fails if
        // the codec stops one recursion short.
        let nested = crate::brush::fill_pattern("stripe", Brush::Solid(Color::BLACK)).unwrap();
        let p = FillPattern::new(
            vec![
                PatternElement::Path {
                    path,
                    fill: Some(PatternPaint::Fixed(Brush::Pattern(Arc::new(nested)))),
                    stroke: Some(Box::new((
                        Stroke::new(0.125).with_caps(Cap::Round),
                        PatternPaint::Fixed(Brush::Solid(rgba(1.0, 0.0, 0.0, 0.5))),
                    ))),
                },
                PatternElement::Shape {
                    name: Arc::from("circle"),
                    at: Point::new(0.5, 0.5),
                    size: 0.25,
                    paint: PatternPaint::Background,
                },
                PatternElement::Text {
                    content: Arc::from("•"),
                    at: Point::new(0.5, 0.75),
                    size: 0.5,
                    family: Some(Arc::from("sans-serif")),
                    paint: PatternPaint::Fixed(Brush::Gradient(
                        Gradient::new_linear((0.0, 0.0), (1.0, 1.0))
                            .with_stops([Color::BLACK, Color::WHITE]),
                    )),
                },
            ],
            Rect::new(0.0, 0.0, 1.0, 1.0),
            Vec2::new(0.5, 0.5),
        )
        .with_transform(Affine::rotate(0.5));
        let b = Brush::Pattern(Arc::new(p));
        let out = roundtrip(&b);
        assert!(crate::scales::value::brush_key_eq(&b, &out));
    }

    #[test]
    fn a_brush_value_round_trips_through_the_table() {
        let v = Value::from(
            Gradient::new_linear((0.0, 0.0), (4.0, 4.0)).with_stops([Color::BLACK, Color::WHITE]),
        );
        let out = roundtrip(&v);
        match (&v, &out) {
            (Value::Brush(a), Value::Brush(b)) => {
                assert!(crate::scales::value::brush_key_eq(a, b))
            }
            _ => panic!("expected a brush value, got {out:?}"),
        }
    }

    #[test]
    fn a_brush_column_round_trips_with_sharing_restored() {
        let brush: Arc<Brush> = Arc::new(Brush::Gradient(
            Gradient::new_linear((0.0, 0.0), (1.0, 0.0)).with_stops([Color::BLACK, Color::WHITE]),
        ));
        let col = DataColumn::Brush(vec![brush.clone(), brush.clone()]);
        let out = roundtrip(&col);
        let DataColumn::Brush(rows) = &out else {
            panic!("expected a brush column, got {out:?}")
        };
        assert_eq!(rows.len(), 2);
        assert!(
            Arc::ptr_eq(&rows[0], &rows[1]),
            "one table entry, shared by every row that referenced it"
        );
        assert!(crate::scales::value::brush_key_eq(&rows[0], &brush));
    }

    #[test]
    fn equal_brushes_share_one_table_entry() {
        let mut t = super::super::intern::WriteTables::default();
        let a: Arc<Brush> = Arc::new(Brush::Solid(Color::BLACK));
        let b: Arc<Brush> = Arc::new(Brush::Solid(Color::BLACK));
        assert_eq!(t.brush(&a), t.brush(&b));
        assert_eq!(t.brushes().len(), 1, "content keying folds them");
    }
}
