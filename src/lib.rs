#![cfg_attr(docsrs, feature(doc_cfg))]
//! `hephaestus` — backend-agnostic 2D scene renderer for data visualization.
//!
//! The public API is the [`scene::SceneBuilder`] trait (what plot
//! code calls) plus the [`backend::Renderer`] trait (what produces
//! pixels). Backends slot in behind cargo features; the initial backend is
//! Vello (GPU compute via wgpu).
//!
//! The intersection of Vello and Blend2D capabilities defines the public
//! surface: no conic Beziers, no stroke alignment, no exotic blend modes, no
//! filter effects. Backend-specific extensions are not exposed.

pub mod backend;
pub mod blend;
pub mod brush;
// The color types live in `zygos` alongside the scales that interpolate
// them; re-exported so `hephaestus::color` keeps naming them.
pub use zygos::color;
pub mod composition;
#[cfg(any(feature = "document-read", feature = "document-write"))]
pub mod document;
pub mod event;
pub mod filter;
pub mod geometry;
#[cfg(any(feature = "png", feature = "jpeg", feature = "tiff", feature = "webp"))]
pub mod image;
pub mod image_registry;
pub mod layout;
pub mod linetype;
pub mod mesh;
pub mod path;
pub mod pattern;
pub mod pick;
pub mod plot;
pub mod primitives;
// Scale primitives (values, ranges, transforms, break algorithms) are
// their own crate, shared with other consumers; re-exported so
// `hephaestus::scales` keeps working.
pub use zygos as scales;
pub mod scene;
pub mod shape;
pub mod stroke;

#[cfg(feature = "png")]
pub mod png;
#[cfg(feature = "svg")]
pub mod svg;

#[cfg(feature = "pdf")]
pub mod pdf;

// `canvas` only has a host to compile on wasm (`wgpu::SurfaceTarget::Canvas`
// is web-only), so on any other target that feature leaves the module out
// entirely rather than pulling in an unreachable one.
#[cfg(any(
    feature = "window",
    all(feature = "canvas", target_arch = "wasm32"),
    all(feature = "webgl", target_arch = "wasm32")
))]
pub mod window;

pub mod text;

// Curated re-exports: the types a caller touches writing a
// hello-world against either API level. Anything more specialised is
// reached through its own module path.
pub use agalma::length::{Length, Margin, MarginPart};
pub use agalma::palette::{Palette, PalettePart, ThemeColor};
pub use agalma::style::{HAlign, VAlign};
pub use blend::{BlendMode, Compose, Mix};
pub use brush::{Brush, Sampling};
pub use color::{lerp_color, rgb, rgb8, rgba, Color, ColorSpace};
pub use filter::Filter;
pub use geometry::{Affine, Point, Rect, Size, Vec2};
pub use image_registry::ImageRegistry;
pub use layout::{
    Axis, Cell, CellId, Extent, Grid, Inset, Layout, Measure, Placement, Respect, Track, WidthHint,
};
pub use linetype::LinetypeStep;
pub use mesh::Mesh;
pub use path::{FillRule, Path};
pub use pick::PickId;
pub use primitives::{
    annular_wedge, arc, circle, clip_polyline, ellipse, offset_polygon, path_to_rings, polygon,
    polyline, rect, regular_polygon, regular_polygon_vertices, round_corners, round_path_corners,
    rounded_rect, segment, wedge, ArcLengthWalker, ArcSample, CornerRounding, EndClip,
    PolygonOptions, PolylineOptions, PolylineSampler, RibbonOptions, TrailingPolicy,
};
pub use scene::{Font, Glyph, GlyphRun, SceneBuilder};
pub use shape::{Shape, ShapeRegistry, ShapeStyle};
pub use stroke::Stroke;

pub use backend::{BackendError, Renderer};

#[cfg(any(feature = "vello", feature = "vello-hybrid"))]
pub use backend::WgpuRenderer;

/// Re-export of the `wgpu` crate version `hephaestus` is built against, so
/// callers integrating the GPU rendering path (see [`WgpuRenderer`]) can pin
/// to the exact types the backend expects.
#[cfg(any(feature = "vello", feature = "vello-hybrid"))]
pub use wgpu;
