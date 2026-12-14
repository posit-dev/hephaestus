//! Codec for the filter vocabulary (`agalma::filter`).
//!
//! This is the format's one deliberately **skippable** enum family, and the
//! exception to the "no graceful-degradation slot" rule stated in
//! `src/document/AGENTS.md`. That rule exists because an approximated
//! *value* — a scale, a geometry — misplaces data silently. A filter is
//! pure effect: dropping one is the defined degradation everywhere else in
//! the system (the scene trait's default body, the warning channel, the
//! PDF backend), so the format degrades the same way.
//!
//! The mechanism, which cannot be retrofitted once documents are in the
//! wild: **every variant payload is length-framed**. A reader that meets a
//! tag it does not know skips the payload and decodes it as
//! [`FilterPrimitive::Unknown`], carrying the raw bytes losslessly — a
//! read/write round trip re-emits the primitive untouched, and a renderer
//! reports it as unsupported. Adding a variant to the vocabulary is
//! therefore a minor-format change: new documents load everywhere,
//! degraded where the primitive is unknown, native where supported.
//!
//! Each nested enum (transfer functions, composite operators, light
//! sources, inputs) is framed the same way so it can grow too. A
//! hand-written impl rather than `impl_codec!`, which has no framing
//! concept; the completeness checks still cover the record fields these
//! types sit in.

use agalma::filter::*;

#[cfg(feature = "document-read")]
use super::codec::{Decode, Reader};
#[cfg(feature = "document-write")]
use super::codec::{Encode, Writer};
#[cfg(feature = "document-read")]
use super::DocumentError;

// ─── framing ────────────────────────────────────────────────────────────────

/// Write `tag` followed by `body` length-prefixed.
#[cfg(feature = "document-write")]
fn framed(w: &mut Writer, tag: u64, body: impl FnOnce(&mut Writer)) {
    w.varint(tag);
    let body = w.detached(body);
    w.bytes(&body);
}

// ─── small leaf codecs ──────────────────────────────────────────────────────

#[cfg(feature = "document-write")]
fn u8_of(w: &mut Writer, v: u8) {
    w.u8(v);
}

#[cfg(feature = "document-write")]
fn encode_input(input: &FilterInput, w: &mut Writer) {
    match input {
        FilterInput::SourceGraphic => framed(w, 0, |_| {}),
        FilterInput::SourceAlpha => framed(w, 1, |_| {}),
        FilterInput::Previous => framed(w, 2, |_| {}),
        FilterInput::Reference(name) => framed(w, 3, |w| w.str(name)),
    }
}

#[cfg(feature = "document-read")]
fn decode_input(r: &mut Reader<'_>) -> Result<FilterInput, DocumentError> {
    let offset = r.pos();
    let tag = r.varint()?;
    let len = r.count()?;
    let end = r.pos() + len;
    let out = match tag {
        0 => FilterInput::SourceGraphic,
        1 => FilterInput::SourceAlpha,
        2 => FilterInput::Previous,
        3 => FilterInput::Reference(Decode::decode(r)?),
        t => {
            return Err(DocumentError::BadDiscriminant {
                type_name: "FilterInput",
                tag: t,
                offset,
            })
        }
    };
    r.skip_to(end, "FilterInput")?;
    Ok(out)
}

#[cfg(feature = "document-write")]
fn encode_transfer(f: &TransferFunction, w: &mut Writer) {
    match f {
        TransferFunction::Identity => framed(w, 0, |_| {}),
        TransferFunction::Table(values) => framed(w, 1, |w| {
            w.varint(values.len() as u64);
            for v in values {
                w.f32(*v);
            }
        }),
        TransferFunction::Linear { slope, intercept } => framed(w, 2, |w| {
            w.f32(*slope);
            w.f32(*intercept);
        }),
        TransferFunction::Gamma {
            amplitude,
            exponent,
            offset,
        } => framed(w, 3, |w| {
            w.f32(*amplitude);
            w.f32(*exponent);
            w.f32(*offset);
        }),
    }
}

#[cfg(feature = "document-read")]
fn decode_transfer(r: &mut Reader<'_>) -> Result<TransferFunction, DocumentError> {
    let offset = r.pos();
    let tag = r.varint()?;
    let len = r.count()?;
    let end = r.pos() + len;
    let out = match tag {
        0 => TransferFunction::Identity,
        1 => {
            let n = r.varint()?;
            let mut values = Vec::with_capacity(n as usize);
            for _ in 0..n {
                values.push(r.f32()?);
            }
            TransferFunction::Table(values)
        }
        2 => TransferFunction::Linear {
            slope: r.f32()?,
            intercept: r.f32()?,
        },
        3 => TransferFunction::Gamma {
            amplitude: r.f32()?,
            exponent: r.f32()?,
            offset: r.f32()?,
        },
        t => {
            return Err(DocumentError::BadDiscriminant {
                type_name: "TransferFunction",
                tag: t,
                offset,
            })
        }
    };
    r.skip_to(end, "TransferFunction")?;
    Ok(out)
}

#[cfg(feature = "document-write")]
fn encode_composite(op: &CompositeOperator, w: &mut Writer) {
    match op {
        CompositeOperator::Over => framed(w, 0, |_| {}),
        CompositeOperator::In => framed(w, 1, |_| {}),
        CompositeOperator::Out => framed(w, 2, |_| {}),
        CompositeOperator::Atop => framed(w, 3, |_| {}),
        CompositeOperator::Xor => framed(w, 4, |_| {}),
        CompositeOperator::Arithmetic { k1, k2, k3, k4 } => framed(w, 5, |w| {
            for k in [k1, k2, k3, k4] {
                w.f32(*k);
            }
        }),
    }
}

#[cfg(feature = "document-read")]
fn decode_composite(r: &mut Reader<'_>) -> Result<CompositeOperator, DocumentError> {
    let offset = r.pos();
    let tag = r.varint()?;
    let len = r.count()?;
    let end = r.pos() + len;
    let out = match tag {
        0 => CompositeOperator::Over,
        1 => CompositeOperator::In,
        2 => CompositeOperator::Out,
        3 => CompositeOperator::Atop,
        4 => CompositeOperator::Xor,
        5 => CompositeOperator::Arithmetic {
            k1: r.f32()?,
            k2: r.f32()?,
            k3: r.f32()?,
            k4: r.f32()?,
        },
        t => {
            return Err(DocumentError::BadDiscriminant {
                type_name: "CompositeOperator",
                tag: t,
                offset,
            })
        }
    };
    r.skip_to(end, "CompositeOperator")?;
    Ok(out)
}

#[cfg(feature = "document-write")]
fn encode_light(light: &LightSource, w: &mut Writer) {
    match light {
        LightSource::Distant { azimuth, elevation } => framed(w, 0, |w| {
            w.f32(*azimuth);
            w.f32(*elevation);
        }),
        LightSource::Point { x, y, z } => framed(w, 1, |w| {
            w.f32(*x);
            w.f32(*y);
            w.f32(*z);
        }),
        LightSource::Spot {
            x,
            y,
            z,
            points_at,
            specular_exponent,
            limiting_cone_angle,
        } => framed(w, 2, |w| {
            w.f32(*x);
            w.f32(*y);
            w.f32(*z);
            for v in [points_at.0, points_at.1, points_at.2] {
                w.f32(v);
            }
            w.f32(*specular_exponent);
            match limiting_cone_angle {
                Some(a) => {
                    w.u8(1);
                    w.f32(*a);
                }
                None => w.u8(0),
            }
        }),
    }
}

#[cfg(feature = "document-read")]
fn decode_light(r: &mut Reader<'_>) -> Result<LightSource, DocumentError> {
    let offset = r.pos();
    let tag = r.varint()?;
    let len = r.count()?;
    let end = r.pos() + len;
    let out = match tag {
        0 => LightSource::Distant {
            azimuth: r.f32()?,
            elevation: r.f32()?,
        },
        1 => LightSource::Point {
            x: r.f32()?,
            y: r.f32()?,
            z: r.f32()?,
        },
        2 => LightSource::Spot {
            x: r.f32()?,
            y: r.f32()?,
            z: r.f32()?,
            points_at: (r.f32()?, r.f32()?, r.f32()?),
            specular_exponent: r.f32()?,
            limiting_cone_angle: match r.u8()? {
                1 => Some(r.f32()?),
                _ => None,
            },
        },
        t => {
            return Err(DocumentError::BadDiscriminant {
                type_name: "LightSource",
                tag: t,
                offset,
            })
        }
    };
    r.skip_to(end, "LightSource")?;
    Ok(out)
}

#[cfg(feature = "document-write")]
fn encode_color_function(f: &ColorFunction, w: &mut Writer) {
    let (tag, v) = match f {
        ColorFunction::Brightness(v) => (0u8, *v),
        ColorFunction::Contrast(v) => (1, *v),
        ColorFunction::Grayscale(v) => (2, *v),
        ColorFunction::HueRotate(v) => (3, *v),
        ColorFunction::Invert(v) => (4, *v),
        ColorFunction::Opacity(v) => (5, *v),
        ColorFunction::Saturate(v) => (6, *v),
        ColorFunction::Sepia(v) => (7, *v),
    };
    u8_of(w, tag);
    w.f32(v);
}

#[cfg(feature = "document-read")]
fn decode_color_function(r: &mut Reader<'_>) -> Result<ColorFunction, DocumentError> {
    let offset = r.pos();
    let tag = r.u8()?;
    let v = r.f32()?;
    Ok(match tag {
        0 => ColorFunction::Brightness(v),
        1 => ColorFunction::Contrast(v),
        2 => ColorFunction::Grayscale(v),
        3 => ColorFunction::HueRotate(v),
        4 => ColorFunction::Invert(v),
        5 => ColorFunction::Opacity(v),
        6 => ColorFunction::Saturate(v),
        7 => ColorFunction::Sepia(v),
        t => {
            return Err(DocumentError::BadDiscriminant {
                type_name: "ColorFunction",
                tag: t as u64,
                offset,
            })
        }
    })
}

// ─── the primitive enum ─────────────────────────────────────────────────────

#[cfg(feature = "document-write")]
pub(super) fn encode_primitive(p: &FilterPrimitive, w: &mut Writer) {
    match p {
        FilterPrimitive::GaussianBlur { std_dev } => framed(w, 0, |w| std_dev.encode(w)),
        FilterPrimitive::DropShadow {
            dx,
            dy,
            std_dev,
            color,
        } => framed(w, 1, |w| {
            dx.encode(w);
            dy.encode(w);
            std_dev.encode(w);
            color.encode(w);
        }),
        FilterPrimitive::Offset { dx, dy } => framed(w, 2, |w| {
            dx.encode(w);
            dy.encode(w);
        }),
        FilterPrimitive::Flood { color } => framed(w, 3, |w| color.encode(w)),
        FilterPrimitive::ColorMatrix { values } => framed(w, 4, |w| {
            for v in values.iter() {
                w.f32(*v);
            }
        }),
        FilterPrimitive::ComponentTransfer { channels } => framed(w, 5, |w| {
            for channel in channels.iter() {
                match channel {
                    Some(f) => {
                        w.u8(1);
                        encode_transfer(f, w);
                    }
                    None => w.u8(0),
                }
            }
        }),
        FilterPrimitive::ConvolveMatrix {
            order,
            kernel,
            divisor,
            bias,
        } => framed(w, 6, |w| {
            w.varint(order.0 as u64);
            w.varint(order.1 as u64);
            w.varint(kernel.len() as u64);
            for v in kernel {
                w.f32(*v);
            }
            match divisor {
                Some(d) => {
                    w.u8(1);
                    w.f32(*d);
                }
                None => w.u8(0),
            }
            w.f32(*bias);
        }),
        FilterPrimitive::Morphology { operator, radius } => framed(w, 7, |w| {
            u8_of(
                w,
                match operator {
                    MorphologyOperator::Dilate => 0,
                    MorphologyOperator::Erode => 1,
                },
            );
            radius.encode(w);
        }),
        FilterPrimitive::Turbulence {
            kind,
            base_frequency,
            num_octaves,
            seed,
        } => framed(w, 8, |w| {
            u8_of(
                w,
                match kind {
                    TurbulenceKind::FractalNoise => 0,
                    TurbulenceKind::Turbulence => 1,
                },
            );
            w.f32(base_frequency.0);
            w.f32(base_frequency.1);
            w.varint(*num_octaves as u64);
            w.f32(*seed);
        }),
        FilterPrimitive::DisplacementMap {
            input,
            scale,
            x_channel,
            y_channel,
        } => framed(w, 9, |w| {
            encode_input(input, w);
            w.f32(*scale);
            u8_of(w, channel_tag(*x_channel));
            u8_of(w, channel_tag(*y_channel));
        }),
        FilterPrimitive::Tile => framed(w, 10, |_| {}),
        FilterPrimitive::Image { href } => framed(w, 11, |w| w.str(href)),
        FilterPrimitive::Blend { mode, input } => framed(w, 12, |w| {
            u8_of(w, blend_tag(*mode));
            encode_input(input, w);
        }),
        FilterPrimitive::Composite { operator, input } => framed(w, 13, |w| {
            encode_composite(operator, w);
            encode_input(input, w);
        }),
        FilterPrimitive::DiffuseLighting {
            surface_scale,
            diffuse_constant,
            light,
        } => framed(w, 14, |w| {
            w.f32(*surface_scale);
            w.f32(*diffuse_constant);
            encode_light(light, w);
        }),
        FilterPrimitive::SpecularLighting {
            surface_scale,
            specular_constant,
            specular_exponent,
            light,
        } => framed(w, 15, |w| {
            w.f32(*surface_scale);
            w.f32(*specular_constant);
            w.f32(*specular_exponent);
            encode_light(light, w);
        }),
        FilterPrimitive::ColorFunction(f) => framed(w, 16, |w| encode_color_function(f, w)),
        FilterPrimitive::DropShadowOnly {
            dx,
            dy,
            std_dev,
            color,
        } => framed(w, 17, |w| {
            dx.encode(w);
            dy.encode(w);
            std_dev.encode(w);
            color.encode(w);
        }),
        FilterPrimitive::InnerGlow {
            width,
            std_dev,
            color,
        } => framed(w, 18, |w| {
            width.encode(w);
            std_dev.encode(w);
            color.encode(w);
        }),
        FilterPrimitive::Unknown { tag, payload } => framed(w, *tag, |w| w.raw(payload)),
    }
}

#[cfg(feature = "document-write")]
fn channel_tag(c: ChannelSelector) -> u8 {
    match c {
        ChannelSelector::R => 0,
        ChannelSelector::G => 1,
        ChannelSelector::B => 2,
        ChannelSelector::A => 3,
    }
}

#[cfg(feature = "document-write")]
fn blend_tag(m: BlendKeyword) -> u8 {
    match m {
        BlendKeyword::Normal => 0,
        BlendKeyword::Multiply => 1,
        BlendKeyword::Screen => 2,
        BlendKeyword::Overlay => 3,
        BlendKeyword::Darken => 4,
        BlendKeyword::Lighten => 5,
        BlendKeyword::ColorDodge => 6,
        BlendKeyword::ColorBurn => 7,
        BlendKeyword::HardLight => 8,
        BlendKeyword::SoftLight => 9,
        BlendKeyword::Difference => 10,
        BlendKeyword::Exclusion => 11,
        BlendKeyword::Hue => 12,
        BlendKeyword::Saturation => 13,
        BlendKeyword::Color => 14,
        BlendKeyword::Luminosity => 15,
    }
}

#[cfg(feature = "document-read")]
fn channel_of(tag: u8, offset: usize) -> Result<ChannelSelector, DocumentError> {
    match tag {
        0 => Ok(ChannelSelector::R),
        1 => Ok(ChannelSelector::G),
        2 => Ok(ChannelSelector::B),
        3 => Ok(ChannelSelector::A),
        t => Err(DocumentError::BadDiscriminant {
            type_name: "ChannelSelector",
            tag: t as u64,
            offset,
        }),
    }
}

#[cfg(feature = "document-read")]
fn blend_of(tag: u8, offset: usize) -> Result<BlendKeyword, DocumentError> {
    Ok(match tag {
        0 => BlendKeyword::Normal,
        1 => BlendKeyword::Multiply,
        2 => BlendKeyword::Screen,
        3 => BlendKeyword::Overlay,
        4 => BlendKeyword::Darken,
        5 => BlendKeyword::Lighten,
        6 => BlendKeyword::ColorDodge,
        7 => BlendKeyword::ColorBurn,
        8 => BlendKeyword::HardLight,
        9 => BlendKeyword::SoftLight,
        10 => BlendKeyword::Difference,
        11 => BlendKeyword::Exclusion,
        12 => BlendKeyword::Hue,
        13 => BlendKeyword::Saturation,
        14 => BlendKeyword::Color,
        15 => BlendKeyword::Luminosity,
        t => {
            return Err(DocumentError::BadDiscriminant {
                type_name: "BlendKeyword",
                tag: t as u64,
                offset,
            })
        }
    })
}

#[cfg(feature = "document-read")]
pub(super) fn decode_primitive(r: &mut Reader<'_>) -> Result<FilterPrimitive, DocumentError> {
    let tag = r.varint()?;
    let len = r.count()?;
    let end = r.pos() + len;
    let out = (|| {
        Ok(match tag {
            0 => FilterPrimitive::GaussianBlur {
                std_dev: Decode::decode(r)?,
            },
            1 => FilterPrimitive::DropShadow {
                dx: Decode::decode(r)?,
                dy: Decode::decode(r)?,
                std_dev: Decode::decode(r)?,
                color: Decode::decode(r)?,
            },
            2 => FilterPrimitive::Offset {
                dx: Decode::decode(r)?,
                dy: Decode::decode(r)?,
            },
            3 => FilterPrimitive::Flood {
                color: Decode::decode(r)?,
            },
            4 => {
                let mut values = Box::new([0.0f32; 20]);
                for v in values.iter_mut() {
                    *v = r.f32()?;
                }
                FilterPrimitive::ColorMatrix { values }
            }
            5 => {
                let channel =
                    |r: &mut Reader<'_>| -> Result<Option<TransferFunction>, DocumentError> {
                        Ok(match r.u8()? {
                            0 => None,
                            _ => Some(decode_transfer(r)?),
                        })
                    };
                FilterPrimitive::ComponentTransfer {
                    channels: Box::new([channel(r)?, channel(r)?, channel(r)?, channel(r)?]),
                }
            }
            6 => {
                let order = (r.varint()? as u32, r.varint()? as u32);
                let n = r.varint()?;
                let mut kernel = Vec::with_capacity(n as usize);
                for _ in 0..n {
                    kernel.push(r.f32()?);
                }
                let divisor = match r.u8()? {
                    0 => None,
                    _ => Some(r.f32()?),
                };
                FilterPrimitive::ConvolveMatrix {
                    order,
                    kernel,
                    divisor,
                    bias: r.f32()?,
                }
            }
            7 => FilterPrimitive::Morphology {
                operator: match r.u8()? {
                    0 => MorphologyOperator::Dilate,
                    _ => MorphologyOperator::Erode,
                },
                radius: Decode::decode(r)?,
            },
            8 => FilterPrimitive::Turbulence {
                kind: match r.u8()? {
                    0 => TurbulenceKind::FractalNoise,
                    _ => TurbulenceKind::Turbulence,
                },
                base_frequency: (r.f32()?, r.f32()?),
                num_octaves: r.varint()? as u32,
                seed: r.f32()?,
            },
            9 => FilterPrimitive::DisplacementMap {
                input: decode_input(r)?,
                scale: r.f32()?,
                x_channel: channel_of(r.u8()?, r.pos())?,
                y_channel: channel_of(r.u8()?, r.pos())?,
            },
            10 => FilterPrimitive::Tile,
            11 => FilterPrimitive::Image {
                href: Decode::decode(r)?,
            },
            12 => FilterPrimitive::Blend {
                mode: blend_of(r.u8()?, r.pos())?,
                input: decode_input(r)?,
            },
            13 => FilterPrimitive::Composite {
                operator: decode_composite(r)?,
                input: decode_input(r)?,
            },
            14 => FilterPrimitive::DiffuseLighting {
                surface_scale: r.f32()?,
                diffuse_constant: r.f32()?,
                light: decode_light(r)?,
            },
            15 => FilterPrimitive::SpecularLighting {
                surface_scale: r.f32()?,
                specular_constant: r.f32()?,
                specular_exponent: r.f32()?,
                light: decode_light(r)?,
            },
            16 => FilterPrimitive::ColorFunction(decode_color_function(r)?),
            17 => FilterPrimitive::DropShadowOnly {
                dx: Decode::decode(r)?,
                dy: Decode::decode(r)?,
                std_dev: Decode::decode(r)?,
                color: Decode::decode(r)?,
            },
            18 => FilterPrimitive::InnerGlow {
                width: Decode::decode(r)?,
                std_dev: Decode::decode(r)?,
                color: Decode::decode(r)?,
            },
            t => {
                // A primitive from a newer writer: capture the payload
                // verbatim so a round trip re-emits it untouched.
                let payload = r.take(end - r.pos())?.to_vec();
                FilterPrimitive::Unknown { tag: t, payload }
            }
        })
    })()?;
    r.skip_to(end, "FilterPrimitive")?;
    Ok(out)
}

// ─── nodes, graphs, the top-level filter ────────────────────────────────────

#[cfg(feature = "document-write")]
impl Encode for FilterNode {
    fn encode(&self, w: &mut Writer) {
        super::codec::write_record(w, |w| {
            encode_primitive(&self.primitive, w);
            encode_input(&self.input, w);
            self.name.encode(w);
        });
    }
}

#[cfg(feature = "document-read")]
impl Decode for FilterNode {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DocumentError> {
        super::codec::read_record(r, "FilterNode", |r| {
            Ok(FilterNode {
                primitive: decode_primitive(r)?,
                input: decode_input(r)?,
                name: Decode::decode(r)?,
            })
        })
    }
}

#[cfg(feature = "document-write")]
impl Encode for Filter {
    fn encode(&self, w: &mut Writer) {
        match self {
            Filter::Single(p) => framed(w, 0, |w| encode_primitive(p, w)),
            Filter::Graph(graph) => framed(w, 1, |w| {
                graph.nodes.encode(w);
                graph.output.encode(w);
            }),
        }
    }
}

#[cfg(feature = "document-read")]
impl Decode for Filter {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DocumentError> {
        let tag = r.varint()?;
        let len = r.count()?;
        let end = r.pos() + len;
        let out = match tag {
            0 => Filter::Single(decode_primitive(r)?),
            1 => Filter::Graph(FilterGraph {
                nodes: Decode::decode(r)?,
                output: Decode::decode(r)?,
            }),
            t => {
                // An unknown top-level form: carry it as an unknown
                // primitive, same lossless rule.
                let payload = r.take(end - r.pos())?.to_vec();
                Filter::Single(FilterPrimitive::Unknown { tag: t, payload })
            }
        };
        r.skip_to(end, "Filter")?;
        Ok(out)
    }
}

#[cfg(all(test, feature = "document"))]
mod tests {
    use super::*;
    use agalma::length::pt;
    use agalma::palette::ThemeColor;

    fn round_trip(filter: &Filter) -> Filter {
        let mut w = Writer::new();
        filter.encode(&mut w);
        let bytes = w.finish();
        let mut r = Reader::new(&bytes);
        Filter::decode(&mut r).expect("decode")
    }

    #[test]
    fn supported_primitives_round_trip() {
        let cases = vec![
            Filter::blur(pt(4.0)),
            Filter::drop_shadow(pt(6.0), pt(10.0), pt(8.0), ThemeColor::Ink),
            Filter::Single(FilterPrimitive::Morphology {
                operator: MorphologyOperator::Erode,
                radius: pt(2.0),
            }),
            Filter::glow(agalma::length::pt(4.0), ThemeColor::Ink),
            Filter::inner_glow(
                agalma::length::pt(3.0),
                agalma::length::pt(2.0),
                ThemeColor::Ink,
            ),
            Filter::Single(FilterPrimitive::DropShadowOnly {
                dx: agalma::length::pt(2.0),
                dy: agalma::length::pt(3.0),
                std_dev: agalma::length::pt(1.5),
                color: ThemeColor::Paper,
            }),
            Filter::Single(FilterPrimitive::Turbulence {
                kind: TurbulenceKind::FractalNoise,
                base_frequency: (0.1, 0.2),
                num_octaves: 3,
                seed: 7.0,
            }),
            Filter::Single(FilterPrimitive::ComponentTransfer {
                channels: Box::new([
                    Some(TransferFunction::Gamma {
                        amplitude: 1.0,
                        exponent: 2.2,
                        offset: 0.0,
                    }),
                    None,
                    Some(TransferFunction::Table(vec![0.0, 0.5, 1.0])),
                    Some(TransferFunction::Identity),
                ]),
            }),
            Filter::Single(FilterPrimitive::SpecularLighting {
                surface_scale: 2.0,
                specular_constant: 1.0,
                specular_exponent: 4.0,
                light: LightSource::Spot {
                    x: 1.0,
                    y: 2.0,
                    z: 30.0,
                    points_at: (0.0, 0.0, 0.0),
                    specular_exponent: 1.0,
                    limiting_cone_angle: Some(40.0),
                },
            }),
            Filter::Graph(FilterGraph {
                nodes: vec![
                    FilterNode {
                        primitive: FilterPrimitive::GaussianBlur { std_dev: pt(3.0) },
                        input: FilterInput::SourceAlpha,
                        name: Some("blurred".into()),
                    },
                    FilterNode {
                        primitive: FilterPrimitive::Composite {
                            operator: CompositeOperator::Arithmetic {
                                k1: 0.0,
                                k2: 1.0,
                                k3: 1.0,
                                k4: 0.0,
                            },
                            input: FilterInput::Reference("blurred".into()),
                        },
                        input: FilterInput::SourceGraphic,
                        name: None,
                    },
                ],
                output: None,
            }),
        ];
        for filter in cases {
            assert_eq!(round_trip(&filter), filter);
        }
    }

    #[test]
    fn an_unknown_variant_is_carried_losslessly() {
        let unknown = Filter::Single(FilterPrimitive::Unknown {
            tag: 42,
            payload: vec![1, 2, 3, 4],
        });
        assert_eq!(round_trip(&unknown), unknown);
    }

    #[test]
    fn a_variant_tail_is_skippable() {
        // A newer writer appended two bytes to a blur's payload: the
        // known part still decodes and the tail is skipped.
        let mut w = Writer::new();
        w.varint(0); // Filter::Single
        let body = w.detached(|w| {
            w.varint(0); // GaussianBlur
            let payload = w.detached(|w| {
                pt(4.0).encode(w);
                w.raw(&[0xAA, 0xBB]); // the "newer" tail
            });
            w.bytes(&payload);
        });
        w.bytes(&body);
        let bytes = w.finish();
        let mut r = Reader::new(&bytes);
        assert_eq!(Filter::decode(&mut r).unwrap(), Filter::blur(pt(4.0)));
    }
}
