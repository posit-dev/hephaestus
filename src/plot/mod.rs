//! High-level, plot-centric API layered on top of the low-level
//! [`SceneBuilder`](crate::scene::SceneBuilder) + [`composition`](crate::composition)
//! surfaces. The architecture is shaped so new geoms / scales /
//! projections drop in additively.
//!
//! The canonical user-facing surface is
//! [`PlotComposition`]. It owns a
//! [`Composition`](crate::composition::Composition) template, a named
//! [`ScaleRegistry`], and a `HashMap<String, Plot>` of attached plots;
//! `view.render(scene, size, dpi)` is the single entry point for
//! rendering. Mutations flow through closures
//! (`view.update_scale("time", |s| …)`, `view.update_plot("price",
//! |p| …)`) so the orchestrator can keep dirty-tracking accurate.
//!
//! Two plots that bind the same scale name share a single mutation site —
//! `view.update_scale("time", |s| s.set_domain_continuous(0.0, 50.0))`
//! updates every plot whose `"x"` (or any other channel) is bound to
//! `"time"`.
//!
//! Power users that want to drive the solve/draw cycle by hand can use
//! the lower-level [`Plot`] primitives directly with an explicit
//! [`ScaleRegistry`]. See `Plot::wire` and `Plot::draw_into`, which
//! runs a plot's draw passes in the order the layering rules ask for.

pub mod chrome;
pub mod composition;
pub mod diff;
pub mod geom;
pub mod interact;
pub mod mutator;
pub mod pick;
#[allow(clippy::module_inception)]
pub mod plot;
pub mod projection;
pub mod scale;
pub mod table;
pub mod theme;
pub mod value;

pub use crate::image_registry;
pub use crate::image_registry::ImageRegistry;
pub use chrome::axis::{Axis, AxisId, AxisPlacement, PolarRing};
pub use chrome::legend::{Legend, LegendId, LegendKeySpec};
pub use composition::{PlotComposition, ScopeEntry, ScopeKind, ValidationIssue};
pub use diff::{diff_columns, diff_positional, KeyIndex};
pub use geom::{
    linetype, BSplineGeom, BuildableGeom, CatmullRomGeom, Channel, ChannelDecl, EllipseGeom,
    ExpectedOutput, Geom, GeomBuilder, GeomContext, GeometryGeom, ImageGeom, Keys, LineGeom,
    PointGeom, PolygonBSplineGeom, PolygonCatmullRomGeom, PolygonGeom, PolygonS9Geom, Raw,
    RectGeom, RibbonBSplineGeom, RibbonCatmullRomGeom, RibbonGeom, RibbonS9Geom, S9Geom,
    ScaleResolver, SegmentGeom, WedgeGeom,
};
pub use geom::{TextFitGeom, TextGeom, TextPathGeom};
pub use interact::{
    Dims, DomainChange, Interaction, InteractionEffect, InteractionOutcome, PanZoom, Reset,
    Surfaces,
};
pub use mutator::{MutatedScene, SceneMutator};
pub use pick::{PlotPart, PlotPath};
pub use plot::{AspectMode, GeomId, Plot};
pub use projection::{ChromeStrategy, CustomProjection, Projection};
pub use scale::{
    AxisSide, BinEdgeError, BreakTarget, InputRange, LabelSpec, LegendSide, OutputRange, Scale,
    ScaleRegistry, ScaleTypeKind, Transform, TransformKind,
};
pub use table::{
    CellAesthetic, Parity, Table, TableCell, TableCellAesthetic, TableCellKind, TableColumn,
    TableColumnRole, TableRow, TableRowRole, TableTextSlot,
};
pub use value::{DataColumn, Date, DateTime, Duration, LinetypeStep, Time, Value};
