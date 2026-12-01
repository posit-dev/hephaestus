//! Text shaping and layout backed by [`parley`].
//!
//! Gated behind the `text` cargo feature. The committed text stack for
//! chrome rendering (axis labels, legends, titles) and the
//! [`crate::plot::geom::TextGeom`] / [`crate::plot::geom::TextFitGeom`] /
//! [`crate::plot::geom::TextPathGeom`] plot geoms. Public surface:
//!
//! - [`TextStyle`] — font / size (pt, DPI-independent) / weight / width /
//!   style (italic / oblique) / OpenType features / variations descriptor.
//! - [`TextRun`] — a shaped string + cached parley layout that implements
//!   [`crate::layout::Measure`], so it drops into a
//!   [`crate::composition::Patch`] slot directly.
//! - [`draw_text`] — bridge from a positioned [`TextRun`] to
//!   [`crate::scene::SceneBuilder::draw_glyphs`].
//!
//! Font discovery uses parley's [`FontContext::new()`], which enumerates
//! system fonts; on machines without common families the layout still works
//! but the rendered glyphs depend on what fontique finds.
//!
//! A host crate that wants to plug in its own shaper can do so by
//! preserving [`TextRun`]'s [`Measure`] impl and [`draw_text`]'s
//! glyph-emission contract — those are the stable surface. Anything
//! inside (parley layout, [`FontContext`] caching) is implementation
//! detail.

#[cfg(feature = "google-fonts")]
pub mod google_fonts;
#[cfg(feature = "google-fonts")]
pub use google_fonts::{fetch_google_font, google_font_cache_dir, GoogleFontError};

pub mod rich;
pub(crate) mod shape_common;

use std::cell::RefCell;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use parley::{AlignmentOptions, FontContext, LayoutContext, PositionedLayoutItem};

use shape_common::font_spec_of;

use crate::brush::Brush;
use crate::geometry::{Affine, Point, Rect};
use crate::layout::{Measure, WidthHint};
use crate::pick::PickId;
use crate::scene::{Decorations, Font, Glyph, GlyphRun, Rule, SceneBuilder, TextGroup, TextSource};
use crate::shape::Shape;
use crate::style_vocab::HAlign;

/// Placeholder brush type for parley — real brushes are passed at draw time.
type B = ();

/// Map the crate's direction-aware [`HAlign`] onto parley's matching
/// logical alignment variants. Parley's physical `Left` / `Right` are
/// unreachable from here by design — resolving them against text
/// direction is the shaper's job.
fn halign_to_parley(align: HAlign) -> parley::Alignment {
    match align {
        HAlign::Start => parley::Alignment::Start,
        HAlign::Center => parley::Alignment::Center,
        HAlign::End => parley::Alignment::End,
        HAlign::Justify => parley::Alignment::Justify,
    }
}

/// Lazy, process-global [`FontContext`]. Constructed on first use; locked
/// for shaping. A single mutex suffices because shaping is cheap and rare
/// relative to per-frame work. `pub(crate)` so [`crate::text::rich`] can
/// share the same font pool as [`TextRun`].
pub(crate) fn font_context() -> &'static Mutex<FontContext> {
    static FC: OnceLock<Mutex<FontContext>> = OnceLock::new();
    FC.get_or_init(|| Mutex::new(FontContext::new()))
}

// ─── Font registration ──────────────────────────────────────────────────────

/// Register every font face in `bytes` with the process-global font
/// context. `bytes` must be a TTF / OTF / TTC / OTC blob; a single
/// collection (TTC / OTC) may register multiple faces. Returns the
/// number of faces registered.
///
/// Subsequent [`TextRun::new`] calls can resolve newly-registered
/// families by name. Registration is process-global and persists for
/// the lifetime of the process.
///
/// A blob that contains no recognisable faces returns `0`; this
/// function never panics on malformed input.
pub fn register_font_bytes(bytes: impl Into<Vec<u8>>) -> usize {
    register_blob(bytes.into())
        .iter()
        .map(|(_, faces)| faces)
        .sum()
}

/// Register every font face in `bytes` and report the family names they
/// landed under, best-first, with no duplicates.
///
/// The counterpart to [`register_font_bytes`] for a caller that has to
/// name the family afterwards — [`set_generic_family`] takes names, and
/// the only place a family's name exists is inside the file. A host with
/// no system fonts (a browser) has to make `sans-serif` resolve to
/// something before any text will shape, and guessing the name from a
/// filename does not survive contact with a real font.
///
/// Empty when the blob holds no recognisable faces; never panics on
/// malformed input.
pub fn register_font_families(bytes: impl Into<Vec<u8>>) -> Vec<String> {
    register_blob(bytes.into())
        .into_iter()
        .map(|(family, _)| family)
        .collect()
}

/// Register a blob, reporting `(family name, face count)` per family.
fn register_blob(bytes: Vec<u8>) -> Vec<(String, usize)> {
    let owned: Arc<Vec<u8>> = Arc::new(bytes);
    let blob = parley::fontique::Blob::new(owned);
    let mut fcx = font_context().lock().expect("font context poisoned");
    let registered = fcx.collection.register_fonts(blob, None);
    // The ids have to be resolved to names while the lock is held, and
    // `register_fonts` borrows the collection, so collect first.
    let counted: Vec<(parley::fontique::FamilyId, usize)> = registered
        .iter()
        .map(|(id, fonts)| (*id, fonts.len()))
        .collect();
    counted
        .into_iter()
        .filter_map(|(id, faces)| {
            fcx.collection
                .family_name(id)
                .map(|name| (name.to_string(), faces))
        })
        .collect()
}

/// The font files backing `family`, as `(bytes, first face index)`
/// pairs — one entry per distinct **file**, not per face.
///
/// Empty when the family isn't known to the font context. Several faces
/// of a family usually live in one file: a collection (TTC / OTC) holds
/// them all, and asking per face would hand back the same multi-megabyte
/// file once each. [`register_font_bytes`] registers every face in a file
/// regardless, so one entry per file loses nothing.
///
/// The counterpart to [`register_font_bytes`]: what this returns can be
/// registered somewhere else to make the same family resolvable there,
/// which is how text survives a trip to a context with no fonts of its
/// own. Note that a system family can be large — macOS's Helvetica is a
/// 2.4 MB collection — so carrying one is a deliberate trade against
/// asking the consumer to supply its own.
pub fn font_faces_for_family(family: &str) -> Vec<(Vec<u8>, u32)> {
    let mut fcx = font_context().lock().expect("font context poisoned");
    let FontContext {
        collection,
        source_cache,
        ..
    } = &mut *fcx;
    let Some(info) = collection.family_by_name(family) else {
        return Vec::new();
    };
    let mut seen = std::collections::HashSet::new();
    info.fonts()
        .iter()
        .filter(|font| seen.insert(font.source().id()))
        .filter_map(|font| {
            let blob = source_cache.get(font.source())?;
            Some((blob.as_ref().to_vec(), font.index()))
        })
        .collect()
}

/// The concrete family names this machine resolves `kind` to, best
/// first.
///
/// A generic family is an indirection through the font context, so it
/// means nothing on its own — asking for `SansSerif` where nothing is
/// registered resolves to nothing at all. Reading the mapping out here
/// and reinstating it with [`set_generic_family`] is what carries a
/// generic across to a context that has never seen a system font.
pub fn generic_family_names(kind: GenericFamilyKind) -> Vec<String> {
    let generic = shape_common::generic_family_to_parley(kind);
    let mut fcx = font_context().lock().expect("font context poisoned");
    let ids: Vec<_> = fcx.collection.generic_families(generic).collect();
    ids.into_iter()
        .filter_map(|id| fcx.collection.family_name(id).map(str::to_string))
        .collect()
}

/// Names of every font family the context knows, in no particular order.
///
/// Empty on a host with no system fonts and nothing registered — a browser,
/// where the collection starts bare — which is what makes this the question to
/// ask before deciding whether a fallback font is needed. On a desktop it
/// enumerates the whole system set, so treat it as "is there anything here",
/// not as a cheap call.
pub fn registered_families() -> Vec<String> {
    let mut fcx = font_context().lock().expect("font context poisoned");
    fcx.collection.family_names().map(str::to_string).collect()
}

/// Point `kind` at `families`, replacing whatever it resolved to.
///
/// Names that aren't registered are skipped, so this is only meaningful
/// after the corresponding [`register_font_bytes`] calls. Process-global,
/// like every other registration here.
pub fn set_generic_family(kind: GenericFamilyKind, families: &[String]) {
    let generic = shape_common::generic_family_to_parley(kind);
    let mut fcx = font_context().lock().expect("font context poisoned");
    let ids: Vec<_> = families
        .iter()
        .filter_map(|name| fcx.collection.family_id(name))
        .collect();
    if !ids.is_empty() {
        fcx.collection
            .set_generic_families(generic, ids.into_iter());
    }
}

/// Read `path` and register the contained fonts via
/// [`register_font_bytes`]. Returns the number of faces registered.
pub fn register_font_path(path: impl AsRef<Path>) -> std::io::Result<usize> {
    let bytes = std::fs::read(path)?;
    Ok(register_font_bytes(bytes))
}

/// Scan `dir` for font files (`.ttf` / `.otf` / `.ttc` / `.otc`,
/// case-insensitive) and register each through [`register_font_path`].
/// Non-recursive — subdirectories are ignored. Returns the total
/// number of faces registered across all files.
pub fn register_font_dir(dir: impl AsRef<Path>) -> std::io::Result<usize> {
    let mut total = 0;
    for entry in std::fs::read_dir(dir.as_ref())? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let ext_ok = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| {
                matches!(
                    e.to_ascii_lowercase().as_str(),
                    "ttf" | "otf" | "ttc" | "otc"
                )
            })
            .unwrap_or(false);
        if ext_ok {
            total += register_font_path(&path)?;
        }
    }
    Ok(total)
}

// ─── TextStyle ───────────────────────────────────────────────────────────────

/// The font-description vocabulary lives in [`crate::style_vocab`],
/// beside the other styling types the theme, the text layer and
/// `scales` all share. Re-exported here because this is where a caller
/// building a [`TextStyle`] reaches for them.
pub use crate::style_vocab::{
    FontFamilyEntry, FontFeatureSetting, FontSpec, FontStyleKind, FontVariationSetting,
    GenericFamilyKind,
};

/// Line-height specification. Mirrors parley's `LineHeight` minus the
/// metrics-relative variant — chrome callers either want a font-size
/// multiplier (the CSS `line-height: 1.2` style) or an absolute pt
/// value, never the metrics-relative form.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LineHeight {
    /// Multiplier of the font size. `Relative(1.2)` = 120% of `size_pt`.
    Relative(f32),
    /// Absolute line height in points (DPI-independent).
    Absolute(f32),
}

impl Default for LineHeight {
    /// `Relative(1.2)` — matches the CSS / typesetting default.
    fn default() -> Self {
        LineHeight::Relative(1.2)
    }
}

/// Shaper-facing text style. Carries every axis the shaper plumbs
/// through to parley — size, family chain, weight, width (CSS
/// `font-width` ratio), style (italic / oblique), OpenType feature
/// toggles, and variable-font variations.
///
/// Sizes are in **points** (1pt = 1/72 inch) — DPI-independent. The
/// conversion to pixels happens inside [`TextRun::new`] using the DPI
/// passed at shaping time.
///
/// Additional axes (letter spacing, decorations, …) are added as
/// chrome paths and geoms call for them.
#[derive(Clone, Debug, PartialEq)]
pub struct TextStyle {
    /// Font size in points (1pt = 1/72 inch).
    pub size_pt: f32,
    /// Ordered fallback chain of font families. Empty falls back to a
    /// generic sans-serif at shape time.
    pub families: Vec<FontFamilyEntry>,
    /// CSS-style font weight (400 = normal, 700 = bold).
    pub weight: u16,
    /// CSS `font-width` ratio — 1.0 = normal, 0.5 = ultra-condensed,
    /// 2.0 = ultra-expanded.
    pub width: f32,
    /// Style axis — upright, italic, or oblique with a slant angle.
    pub style: FontStyleKind,
    /// Line height — relative-to-size multiplier or absolute pt.
    pub line_height: LineHeight,
    /// Letter spacing (tracking) in 1/1000 em — extra horizontal
    /// advance inserted between every pair of glyphs, as a fraction of
    /// the font size, so `20.0` is `0.02 em` and reads the same at
    /// every size. `0.0` is the natural font advance; positive values
    /// loosen, negative values tighten. Marquee's unit, and the one
    /// [`rich::StyleDelta`](crate::text::rich::StyleDelta) uses, so a
    /// value crosses between the two shapers unchanged.
    pub tracking: f32,
    /// Underline the text. Drawn at the font's reported underline
    /// position and thickness; the brush passed to [`draw_text`] is
    /// reused for the decoration line.
    pub underline: bool,
    /// Strike through the text. Drawn at the font's reported
    /// strikethrough position and thickness; brush reused as above.
    pub strikethrough: bool,
    /// OpenType feature toggles applied to the whole run.
    pub features: Vec<FontFeatureSetting>,
    /// Variable-font axis values applied to the whole run.
    pub variations: Vec<FontVariationSetting>,
}

impl TextStyle {
    /// Construct a style with the given point size, empty family chain
    /// (defaults to sans-serif at shape time), weight `400`, normal
    /// width and style, no letter spacing, no features, no variations.
    pub fn new(size_pt: f32) -> Self {
        Self {
            size_pt,
            families: Vec::new(),
            weight: 400,
            width: 1.0,
            style: FontStyleKind::Normal,
            line_height: LineHeight::default(),
            tracking: 0.0,
            underline: false,
            strikethrough: false,
            features: Vec::new(),
            variations: Vec::new(),
        }
    }

    /// Set the preferred font family to a single named face. Replaces
    /// any previously-set chain.
    pub fn family(mut self, name: impl Into<String>) -> Self {
        self.families = vec![FontFamilyEntry::Named(name.into())];
        self
    }

    /// Replace the family fallback chain with the given iterator.
    pub fn families(mut self, entries: impl IntoIterator<Item = FontFamilyEntry>) -> Self {
        self.families = entries.into_iter().collect();
        self
    }

    /// Append a generic family category to the fallback chain.
    pub fn generic_family(mut self, kind: GenericFamilyKind) -> Self {
        self.families.push(FontFamilyEntry::Generic(kind));
        self
    }

    /// Set the CSS-style font weight (400 = normal, 700 = bold).
    pub fn weight(mut self, w: u16) -> Self {
        self.weight = w;
        self
    }

    /// Set the CSS `font-width` ratio (1.0 = normal).
    pub fn width(mut self, ratio: f32) -> Self {
        self.width = ratio;
        self
    }

    /// Convenience — toggle the `Italic` style. `true` sets the style
    /// to `Italic`; `false` sets it back to `Normal`.
    pub fn italic(mut self, yes: bool) -> Self {
        self.style = if yes {
            FontStyleKind::Italic
        } else {
            FontStyleKind::Normal
        };
        self
    }

    /// Set the style axis directly (Normal / Italic / Oblique).
    pub fn style(mut self, kind: FontStyleKind) -> Self {
        self.style = kind;
        self
    }

    /// Set the line height.
    pub fn line_height(mut self, lh: LineHeight) -> Self {
        self.line_height = lh;
        self
    }

    /// Set the letter spacing (tracking) in 1/1000 em — `20.0` is
    /// `0.02 em`. Positive values loosen the glyph advance, negative
    /// values tighten it; `0.0` is the natural advance. Relative to the
    /// font size, so it survives a change of size.
    pub fn tracking(mut self, per_mille_em: f32) -> Self {
        self.tracking = per_mille_em;
        self
    }

    /// Toggle the underline decoration. The line is drawn at the
    /// font's reported underline position and thickness, in the same
    /// brush as the text.
    pub fn underline(mut self, yes: bool) -> Self {
        self.underline = yes;
        self
    }

    /// Toggle the strikethrough decoration. The line is drawn at the
    /// font's reported strikethrough position and thickness, in the
    /// same brush as the text.
    pub fn strikethrough(mut self, yes: bool) -> Self {
        self.strikethrough = yes;
        self
    }

    /// Replace the OpenType feature settings.
    pub fn features(mut self, items: impl IntoIterator<Item = FontFeatureSetting>) -> Self {
        self.features = items.into_iter().collect();
        self
    }

    /// Replace the variable-font axis assignments.
    pub fn variations(mut self, items: impl IntoIterator<Item = FontVariationSetting>) -> Self {
        self.variations = items.into_iter().collect();
        self
    }
}

impl Default for TextStyle {
    fn default() -> Self {
        Self::new(14.0)
    }
}

// ─── TextRun ─────────────────────────────────────────────────────────────────

/// Shaped text — built once, re-laid-out cheaply on width changes.
///
/// Implements [`Measure`] so it can be dropped into a
/// [`crate::composition::Patch::slot`] via
/// [`crate::layout::Cell::measured`].
pub struct TextRun {
    layout: RefCell<parley::Layout<B>>,
    min_width: f32,
    /// Natural unwrapped content width — the layout's width when broken
    /// at no constraint. Used by label-style geoms (TextGeom) that want
    /// to anchor against the text's intrinsic dimensions.
    natural_width: f32,
    /// Natural unwrapped content height — single-line height for a
    /// single-line text.
    natural_height: f32,
    /// The `(width, alignment)` of the last `break_all_lines` call —
    /// `None` means "haven't broken yet". `set_max_width` short-circuits
    /// on a repeat request, which is what makes the layout solver's
    /// repeated probes cheap.
    last_break: RefCell<Option<(f32, HAlign)>>,
    /// The string this run was shaped from. Parley's layout stores byte
    /// ranges into a text it does not own, so a backend that emits text
    /// as text has nothing to index without this.
    source: String,
    /// How the face was asked for, kept so a glyph run can name its font.
    font_spec: FontSpec,
    /// Stable identity for this shaped run, so every pass over it at one
    /// position agrees on which block the glyphs belong to.
    group: TextGroup,
}

thread_local! {
    /// Parley's shaping scratch space, reused across every plain
    /// `TextRun`. `LayoutContext::new` allocates several caches, and a
    /// dense plot shapes hundreds of labels a frame, so a fresh context
    /// per run threw that work away every time.
    ///
    /// Held per thread rather than globally because it's borrowed `&mut`
    /// for the whole build; it pairs with the process-global
    /// [`font_context`] mutex, which is taken first and released after
    /// the layout is built. Mirrors `text::rich::shape`'s context.
    static PLAIN_LAYOUT_CONTEXT: RefCell<LayoutContext<B>> =
        RefCell::new(LayoutContext::new());
}

impl TextRun {
    /// Shape `text` with `style` at `dpi` (typically 96 for screen output).
    /// The point-size on `style` is converted to pixels via
    /// `size_px = size_pt * dpi / 72` before parley shapes the glyphs.
    /// Full shaping cost is paid here; later calls to
    /// [`Measure::height_at`] and [`draw_text`] only re-break lines.
    pub fn new(text: &str, style: &TextStyle, dpi: f64) -> Self {
        let fcx_mutex = font_context();
        let mut fcx = fcx_mutex.lock().expect("font context poisoned");
        let (layout, widths, natural_height) = PLAIN_LAYOUT_CONTEXT.with(|lcx| {
            let mut lcx = lcx.borrow_mut();
            let mut builder = lcx.ranged_builder(&mut fcx, text, 1.0, true);

            shape_common::push_style_defaults(&mut builder, style, dpi);

            let mut layout: parley::Layout<B> = builder.build(text);
            // Initial unconstrained break — gives us valid line data so
            // `calculate_content_widths` returns meaningful numbers and `lines()`
            // works for callers that draw without solving a composition first.
            layout.break_all_lines(None);
            layout.align(parley::Alignment::Start, AlignmentOptions::default());
            let widths = layout.calculate_content_widths();
            // The unconstrained natural height — typically the single-line
            // height for one paragraph of text.
            let natural_height = layout.height();
            (layout, widths, natural_height)
        });

        Self {
            layout: RefCell::new(layout),
            min_width: widths.min,
            natural_width: widths.max,
            natural_height,
            last_break: RefCell::new(None),
            source: text.to_string(),
            font_spec: font_spec_of(style),
            group: TextGroup::next(),
        }
    }

    /// The string this run was shaped from.
    pub fn text(&self) -> &str {
        &self.source
    }

    /// How the face was asked for — the CSS-shaped description a
    /// backend emitting text as text needs in order to name the font.
    pub fn font_spec(&self) -> &FontSpec {
        &self.font_spec
    }

    /// Re-break lines at `max_width` pixels, applying `alignment` to the
    /// resulting layout. Equivalent to `Measure::height_at(max_width, _)`
    /// but exposed for callers that want to draw without first running
    /// through a composition solve.
    ///
    /// `alignment` controls justification within the wrap box:
    /// [`HAlign::Start`] leaves every line flush against the leading
    /// edge; `Center` / `End` / `Justify` apply the matching
    /// direction-aware alignment.
    pub fn set_max_width(&self, max_width: f32, alignment: HAlign) -> f32 {
        if *self.last_break.borrow() == Some((max_width, alignment)) {
            return self.layout.borrow().height();
        }
        let mut layout = self.layout.borrow_mut();
        layout.break_all_lines(Some(max_width));
        layout.align(halign_to_parley(alignment), AlignmentOptions::default());
        *self.last_break.borrow_mut() = Some((max_width, alignment));
        layout.height()
    }

    /// Natural unwrapped content width in pixels — the width the text
    /// would occupy if laid out on a single line per paragraph break in
    /// the source. Computed once at construction; stable regardless of
    /// subsequent [`Self::set_max_width`] calls. Used by label-style
    /// geoms to anchor the text against its intrinsic dimensions.
    pub fn natural_width(&self) -> f64 {
        self.natural_width as f64
    }

    /// Min-content width in pixels — the longest unbreakable cluster.
    /// The lower bound any wrap width is floored at.
    pub fn min_width(&self) -> f64 {
        self.min_width as f64
    }

    /// Natural unwrapped content height in pixels. Stable across
    /// [`Self::set_max_width`] calls.
    pub fn natural_height(&self) -> f64 {
        self.natural_height as f64
    }

    /// Current laid-out height in pixels — reflects the most recent
    /// [`Self::set_max_width`] / [`Measure::height_at`] call. Equals
    /// [`Self::natural_height`] when no wrap has been requested.
    pub fn current_height(&self) -> f64 {
        self.layout.borrow().height() as f64
    }

    /// Actual rendered content width in pixels — the widest line in
    /// the current layout. Reflects the most recent line-break, so
    /// when [`Self::set_max_width`] has been called the result is the
    /// actual wrapped width (usually less than the constraint, since
    /// parley breaks at word boundaries). When no wrap has been
    /// requested the layout is single-line and this matches
    /// [`Self::natural_width`].
    pub fn content_width(&self) -> f64 {
        let layout = self.layout.borrow();
        let mut max_w = 0.0_f32;
        for line in layout.lines() {
            let w = line.metrics().advance;
            if w > max_w {
                max_w = w;
            }
        }
        max_w as f64
    }

    /// Offset from the layout's top edge to the baseline of the
    /// first line, in pixels. Differs from the font's `ascent`
    /// metric when the resolved line height includes leading — the
    /// baseline sits below the typographic ascent by half the
    /// leading. Used by chrome labels to convert between
    /// baseline-anchored and top-anchored positioning.
    pub fn baseline_offset(&self) -> f64 {
        let layout = self.layout.borrow();
        let mut iter = layout.lines();
        match iter.next() {
            Some(line) => line.metrics().baseline as f64,
            None => 0.0,
        }
    }

    /// Cap-height of the first run, in pixels — distance from the
    /// baseline to the top of capital letters. Falls back to
    /// `x_height` (and then `0.7 × ascent` as a last resort) when
    /// the font doesn't report cap-height. Used by axis / legend
    /// label centering: a numeric or uppercase label centered on
    /// `cap_height` looks visually balanced against its tick or
    /// swatch, whereas centering on the full `natural_height`
    /// reserves descender space the glyphs don't occupy and shifts
    /// the visual centre off-target.
    pub fn cap_height(&self) -> f64 {
        let layout = self.layout.borrow();
        let mut lines_iter = layout.lines();
        let line = match lines_iter.next() {
            Some(l) => l,
            None => return 0.0,
        };
        let ascent_fallback = line.metrics().ascent as f64;
        let mut result: Option<f64> = None;
        for item in line.items() {
            if let PositionedLayoutItem::GlyphRun(gr) = item {
                let m = gr.run().metrics();
                if let Some(h) = m.cap_height.or(m.x_height) {
                    result = Some(h as f64);
                    break;
                }
            }
        }
        result.unwrap_or(ascent_fallback * 0.7)
    }

    /// Font descender of the last line in the current layout, in
    /// pixels. Used by background-rect geoms to apply the
    /// ggplot2 `geom_label`-style padding rebalance — bump top padding
    /// up to at least the descender and reduce bottom padding by the
    /// same — so visible glyphs centre vertically in the rect even
    /// when the last line has no descenders ("men" vs "jay").
    pub fn last_line_descender(&self) -> f64 {
        let layout = self.layout.borrow();
        layout
            .lines()
            .last()
            .map(|line| line.metrics().descent as f64)
            .unwrap_or(0.0)
    }

    /// Y position of the first line's ascender top, relative to the
    /// layout's top edge. Equivalent to the top half-leading on the
    /// first line — the empty pixels above the visible glyphs that
    /// the line-box reserves on its way to `line-height`.
    pub fn first_line_ascender_offset(&self) -> f64 {
        let layout = self.layout.borrow();
        let result = layout
            .lines()
            .next()
            .map(|line| {
                let m = line.metrics();
                (m.baseline as f64) - (m.ascent as f64)
            })
            .unwrap_or(0.0);
        result
    }

    /// Y position of the last line's descender bottom, relative to
    /// the layout's top edge. Equivalent to `current_height - bottom
    /// half-leading on the last line`.
    pub fn last_line_descender_offset_from_top(&self) -> f64 {
        let layout = self.layout.borrow();
        let result = layout
            .lines()
            .last()
            .map(|line| {
                let m = line.metrics();
                (m.baseline as f64) + (m.descent as f64)
            })
            .unwrap_or(0.0);
        result
    }

    /// Inked height of the current layout — from the first line's
    /// ascender top to the last line's descender bottom, with
    /// leading appearing only *between* lines (not above the first
    /// or below the last). The natural text box.
    pub fn inked_height(&self) -> f64 {
        (self.last_line_descender_offset_from_top() - self.first_line_ascender_offset()).max(0.0)
    }
}

impl Measure for TextRun {
    fn width_hint(&self, _dpi: f64) -> WidthHint {
        // The min width is the longest unbreakable cluster — a safe lower
        // bound for any wrap width. The Auto column will pick the max of
        // this and other contributions.
        WidthHint::Min(self.min_width as f64)
    }

    fn height_at(&self, width: f64, _dpi: f64) -> f64 {
        // Re-break at the requested width, then report the *inked*
        // height (first-line ascender top → last-line descender
        // bottom). Leading lives only between lines, not above the
        // first or below the last, so a chrome slot sized off this
        // measure hugs the visible glyphs instead of inheriting the
        // empty half-leading the line-box reserves.
        let _ = self.set_max_width(width as f32, HAlign::Start);
        self.inked_height()
    }
}

// ─── Per-glyph access ────────────────────────────────────────────────────────

/// One positioned glyph extracted from a [`TextRun`] alongside the font
/// and font-size needed to emit a [`GlyphRun`] containing it. Used by
/// callers that need per-glyph affine transforms — e.g. `TextPathGeom`
/// placing each glyph at a different point along a curve.
///
/// `x` / `y` are cumulative offsets from the run origin (the same units
/// the parley layout uses); `advance` is the glyph's horizontal advance
/// (how much arc length the glyph occupies in flow direction).
#[derive(Clone)]
pub struct LaidGlyph {
    pub id: u32,
    pub x: f32,
    pub y: f32,
    pub advance: f32,
    pub font: Font,
    pub font_size: f32,
}

/// Walk `run`'s laid-out lines and yield every glyph as a [`LaidGlyph`].
/// [`TextRun::new`] does not currently produce inline boxes, but the
/// iteration accepts whatever parley emits, ignoring non-glyph items.
pub fn run_layout_glyphs(run: &TextRun) -> Vec<LaidGlyph> {
    let layout = run.layout.borrow();
    let mut out = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(gr) = item else {
                continue;
            };
            let prun = gr.run();
            let font = Font::from_data(prun.font().clone());
            let font_size = prun.font_size();
            for g in gr.positioned_glyphs() {
                out.push(LaidGlyph {
                    id: g.id,
                    x: g.x,
                    y: g.y,
                    advance: g.advance,
                    font: font.clone(),
                    font_size,
                });
            }
        }
    }
    out
}

/// One underline or strikethrough rule over a span of a laid-out run.
///
/// `x0` / `x1` are cumulative offsets from the run origin, in the same
/// units as [`LaidGlyph::x`]; `dy` locates the rule's centreline
/// relative to the run's first baseline in screen (y-down) pixels.
#[derive(Clone, Copy)]
pub struct LaidRule {
    /// Start of the rule along the flow axis.
    pub x0: f32,
    /// End of the rule along the flow axis.
    pub x1: f32,
    /// Centreline offset from the run's first baseline, screen y-down.
    pub dy: f32,
    /// Rule thickness in pixels, from the font's metrics.
    pub thickness: f32,
}

/// Walk `run`'s laid-out lines and yield every underline /
/// strikethrough rule its style asks for.
///
/// Positioned in the same frame as [`run_layout_glyphs`], so a caller
/// that stamps glyphs individually — text on a curve — can draw the
/// decorations itself rather than relying on [`draw_text`]'s
/// axis-aligned rectangles.
pub fn run_layout_rules(run: &TextRun) -> Vec<LaidRule> {
    let layout = run.layout.borrow();
    let mut out = Vec::new();
    let mut first_baseline: Option<f32> = None;
    for line in layout.lines() {
        let baseline = line.metrics().baseline;
        let origin = *first_baseline.get_or_insert(baseline);
        let line_dy = baseline - origin;
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(gr) = item else {
                continue;
            };
            let prun = gr.run();
            let x0 = gr.offset();
            let x1 = x0 + gr.advance();
            for span in shape_common::rule_spans(gr.style(), prun.metrics(), x0, x1, line_dy) {
                out.push(LaidRule {
                    x0: span.x0,
                    x1: span.x1,
                    dy: span.dy,
                    thickness: span.thickness,
                });
            }
        }
    }
    out
}

// ─── Glyph markers ──────────────────────────────────────────────────────────

/// Shape `text` with `style` and return a single-glyph [`Shape`]
/// suitable for registering as a [`crate::shape::ShapeRegistry`] entry
/// and using as a [`crate::plot::geom::PointGeom`] marker or
/// linetype-pattern stamp.
///
/// Most callers pass a single character (letter, common symbol, single-
/// codepoint emoji). Multi-codepoint sequences are also accepted —
/// e.g. country-flag emoji like 🇩🇰 (regional indicator D + K) — as
/// long as the resolved font ligates them into one composite glyph
/// (Apple Color Emoji, Noto Color Emoji, … all do this for flags).
/// Shaping happens once here; the draw path is a single
/// `scene.draw_glyphs` call with no per-frame shaping cost.
///
/// The em-space bbox / glyph origin are computed via a fixed-size probe
/// shaping (64 px) and divided back to em-units, so the returned shape
/// is independent of the size at which it is eventually rendered.
///
/// The default anchor is `(-0.5, 0)` — back-edge convention, matching
/// vector point shapes — so the marker drops into mode-B endpoint
/// placement sensibly. Mode-A placements (PointGeom, linetype markers
/// centred on the curve) ignore the anchor.
///
/// # Panics
///
/// Panics if shaping `text` produces zero or more than one glyph. A
/// non-ligated multi-codepoint sequence (the font lacks the
/// substitution, or the input is two separate characters like `"AB"`)
/// will trip this — marker shapes are intentionally restricted to a
/// single glyph.
pub fn glyph_marker(text: &str, style: &TextStyle) -> Shape {
    match glyph_marker_inner(text, style) {
        Ok(shape) => shape,
        Err(count) => panic!(
            "glyph_marker({text:?}): shaped to {count} glyphs, but markers require exactly 1 \
             (multi-codepoint inputs must ligate to a single composite glyph in the resolved \
             font)"
        ),
    }
}

/// [`glyph_marker`] without the panic: `None` when `text` does not shape
/// to exactly one glyph.
///
/// Whether a sequence ligates depends on the fonts the running process
/// happens to have, so a caller rebuilding a shape it did not resolve
/// itself — loading a plot document, say — cannot know in advance that
/// it will succeed. Such a caller wants to carry on without the marker
/// rather than take down the load.
pub fn try_glyph_marker(text: &str, style: &TextStyle) -> Option<Shape> {
    glyph_marker_inner(text, style).ok()
}

/// The shared body. `Err` carries the glyph count, which is what makes
/// [`glyph_marker`]'s panic say how far off the input was.
fn glyph_marker_inner(text: &str, style: &TextStyle) -> Result<Shape, usize> {
    // Probe shapes at a known pixel size so the returned em-space
    // bbox divides cleanly back to em units; the marker is resampled
    // to the caller's `size_pt` at draw time. Shape with DPI = 96 so
    // `PROBE_PT * 96 / 72 = PROBE_PX = 64`.
    const PROBE_PX: f32 = 64.0;
    const PROBE_PT: f32 = PROBE_PX * 72.0 / 96.0;
    let probe = TextStyle {
        size_pt: PROBE_PT,
        families: style.families.clone(),
        weight: style.weight,
        width: style.width,
        style: style.style,
        line_height: style.line_height,
        tracking: style.tracking,
        underline: false,
        strikethrough: false,
        features: style.features.clone(),
        variations: style.variations.clone(),
    };
    let run = TextRun::new(text, &probe, 96.0);
    let laid = run_layout_glyphs(&run);
    if laid.len() != 1 {
        return Err(laid.len());
    }
    let g = &laid[0];
    let s = PROBE_PX as f64;
    let em_origin = Point::new(g.x as f64 / s, g.y as f64 / s);
    // em_bbox is `(0, _, advance, _)` horizontally and `(centre_y -
    // h/2, centre_y + h/2)` vertically, with:
    //  - `centre_y = natural_height / 2` — the layout middle, which
    //    coincides with the visible centre for emoji whose bitmap is
    //    positioned to span the full line (Apple Color Emoji and
    //    similar). Latin caps end up slightly above this centre but
    //    close enough for marker use.
    //  - `h = ascender (= em_origin.y)` — gives a sizing reference that
    //    matches the vector-shape convention: `linewidth_px /
    //    bbox.height()` becomes `linewidth_px / ascender`, and
    //    `GLYPH_BBOX_REFERENCE / bbox.height()` in PointGeom matches
    //    vector circle's effective height. The extra ~1.18× boost
    //    needed to make linetype glyphs fill the linewidth visually
    //    (visible ink is ~85% of the ascender) is applied inside
    //    `emit_marker_shape`'s glyph branch, so PointGeom stays at the
    //    natural circle-matched size.
    let advance_em = run.content_width() / s;
    let natural_h_em = run.natural_height() / s;
    let centre_y = natural_h_em / 2.0;
    let h = em_origin.y;
    let em_bbox = Rect::new(0.0, centre_y - h / 2.0, advance_em, centre_y + h / 2.0);
    let anchor = Point::new(-0.5, 0.0);
    Ok(Shape::glyph_with_source(
        g.font.clone(),
        g.id,
        em_bbox,
        em_origin,
        anchor,
        crate::shape::GlyphSource {
            text: text.to_string(),
            style: style.clone(),
        },
    ))
}

// ─── Drawing ────────────────────────────────────────────────────────────────

/// Draw `run` at `(x, y)` (top-left of the layout box) into `scene`,
/// tagging every emitted glyph with `pick_id`.
///
/// Requires that [`TextRun::set_max_width`] or [`Measure::height_at`] has
/// been called at least once with the desired wrap width; otherwise the
/// layout is laid out unconstrained (one line per paragraph break in the
/// source text).
///
/// `transform` is applied to the glyph run as a whole (used by rotated
/// labels — pass `Affine::IDENTITY` for unrotated text). The transform
/// runs after glyph placement, so it rotates / scales the entire laid-out
/// box around its own pivot rather than per-glyph.
///
/// Pass [`PickId::Skip`] for non-interactive chrome (titles, axis
/// labels); pass `PickId::Id(ticket)` for picking-enabled labels (e.g.
/// `TextGeom` rows).
pub fn draw_text<S: SceneBuilder + ?Sized>(
    scene: &mut S,
    run: &TextRun,
    x: f64,
    y: f64,
    brush: &Brush,
    transform: Affine,
    pick_id: PickId,
) {
    let layout = run.layout.borrow();
    let group = run.group.for_placement(x, y, transform);
    let mut cursor = shape_common::GlyphRunCursor::default();
    // Glyphs first, decorations after — see the note on `pending` below.
    let mut pending: Vec<DecorationRect> = Vec::new();
    for line in layout.lines() {
        cursor.start_line();
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(gr) = item else {
                cursor.skip_item();
                continue; // inline boxes — unsupported
            };
            let prun = gr.run();
            let font = Font::from_data(prun.font().clone());
            let glyphs: Vec<Glyph> = gr
                .positioned_glyphs()
                .map(|g| Glyph {
                    id: g.id,
                    x: x as f32 + g.x,
                    y: y as f32 + g.y,
                })
                .collect();
            if glyphs.is_empty() {
                continue;
            }
            let glyph_start = cursor.advance(&gr, glyphs.len());
            let style = gr.style();
            let metrics = prun.metrics();
            let baseline = gr.baseline();
            let run_x0 = x as f32 + gr.offset();
            let run_x1 = run_x0 + gr.advance();
            // Skrifa exposes decoration offsets in font-typography
            // convention (Y-UP, relative to baseline): underline
            // offset typically negative (below baseline in
            // typography), strikeout offset typically positive
            // (above baseline in typography). In our screen Y-DOWN
            // frame we SUBTRACT to flip.
            let underline = style.underline.as_ref().map(|deco| Rule {
                thickness: deco.size.unwrap_or(metrics.underline_size).max(0.0),
                offset: deco.offset.unwrap_or(metrics.underline_offset),
            });
            let strikethrough = style.strikethrough.as_ref().map(|deco| Rule {
                thickness: deco.size.unwrap_or(metrics.strikethrough_size).max(0.0),
                offset: deco.offset.unwrap_or(metrics.strikethrough_offset),
            });
            let text_range = shape_common::text_range_of_run(&gr, glyph_start, glyphs.len());
            let source = text_range.map(|r| TextSource {
                text: &run.source[r],
                font: &run.font_spec,
                advance: gr.advance(),
                rtl: prun.is_rtl(),
                decorations: Decorations {
                    underline,
                    strikethrough,
                },
                link: None,
                group,
            });
            let glyph_run = GlyphRun {
                font: &font,
                font_size: prun.font_size(),
                transform,
                glyph_transform: None,
                brush,
                brush_alpha: 1.0,
                hint: false,
                glyphs: &glyphs,
                style: None,
                source,
            };
            scene.draw_glyphs(&glyph_run, pick_id);
            // Underline / strikethrough decorations are emitted as
            // axis-aligned filled rectangles in the same pre-transform
            // coordinate frame as the glyphs, so any rotation supplied
            // via `transform` rotates them with the text.
            //
            // Held back until every glyph run is out so one block's runs
            // are contiguous, which is what lets a backend gather them
            // into a single text element. A rule never overlaps a later
            // run's glyphs, so the deferral does not change the picture.
            for rule in [underline, strikethrough].into_iter().flatten() {
                pending.push(DecorationRect {
                    x0: run_x0,
                    x1: run_x1,
                    top: y as f32 + baseline - rule.offset,
                    thickness: rule.thickness,
                });
            }
        }
    }
    for rect in pending {
        emit_decoration_rect(scene, rect, brush, transform, pick_id);
    }
}

/// Emit a stroke-only pass over `run` at `(x, y)`. Each glyph is
/// outlined using `stroke_brush` and the supplied [`crate::stroke::Stroke`]
/// instead of filled.
///
/// Intended to be called *before* [`draw_text`] when an outlined text
/// effect is wanted — the stroke pass sits behind the fill pass so the
/// outline appears around the visible glyph edge. Decorations
/// (underline / strikethrough) are not emitted by this function; let
/// [`draw_text`] handle them on the fill pass.
///
/// `pick_id` controls the picking record for the stroke pass. Geom
/// code should pass [`PickId::Skip`] here so the picking surface is
/// owned by the fill pass that follows.
#[allow(clippy::too_many_arguments)]
pub fn draw_text_outline<S: SceneBuilder + ?Sized>(
    scene: &mut S,
    run: &TextRun,
    x: f64,
    y: f64,
    stroke_brush: &Brush,
    stroke: &crate::stroke::Stroke,
    transform: Affine,
    pick_id: PickId,
) {
    let layout = run.layout.borrow();
    // The same group the fill pass will derive, so a backend emitting
    // text as text can recognise the two passes as one piece of text
    // and give it a stroke and a fill rather than stacking two copies.
    let group = run.group.for_placement(x, y, transform);
    let mut cursor = shape_common::GlyphRunCursor::default();
    for line in layout.lines() {
        cursor.start_line();
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(gr) = item else {
                cursor.skip_item();
                continue;
            };
            let prun = gr.run();
            let font = Font::from_data(prun.font().clone());
            let glyphs: Vec<Glyph> = gr
                .positioned_glyphs()
                .map(|g| Glyph {
                    id: g.id,
                    x: x as f32 + g.x,
                    y: y as f32 + g.y,
                })
                .collect();
            if glyphs.is_empty() {
                continue;
            }
            let glyph_start = cursor.advance(&gr, glyphs.len());
            let source = shape_common::text_range_of_run(&gr, glyph_start, glyphs.len()).map(|r| {
                TextSource {
                    text: &run.source[r],
                    font: &run.font_spec,
                    advance: gr.advance(),
                    rtl: prun.is_rtl(),
                    // Decorations belong to the fill pass, which draws
                    // them; declaring them here would double the rule.
                    decorations: Decorations::default(),
                    link: None,
                    group,
                }
            });
            let glyph_run = GlyphRun {
                font: &font,
                font_size: prun.font_size(),
                transform,
                glyph_transform: None,
                brush: stroke_brush,
                brush_alpha: 1.0,
                hint: false,
                glyphs: &glyphs,
                style: Some(stroke),
                source,
            };
            scene.draw_glyphs(&glyph_run, pick_id);
        }
    }
}

/// One filled axis-aligned rectangle representing an underline or
/// strikethrough decoration. Bundled as a struct to keep the
/// `emit_decoration_rect` helper from accumulating positional args.
struct DecorationRect {
    x0: f32,
    x1: f32,
    top: f32,
    thickness: f32,
}

fn emit_decoration_rect<S: SceneBuilder + ?Sized>(
    scene: &mut S,
    deco: DecorationRect,
    brush: &Brush,
    transform: Affine,
    pick_id: PickId,
) {
    let DecorationRect {
        x0,
        x1,
        top,
        thickness,
    } = deco;
    if !thickness.is_finite() || thickness <= 0.0 || x1 <= x0 {
        return;
    }
    let rect = Rect::new(x0 as f64, top as f64, x1 as f64, (top + thickness) as f64);
    let path: crate::path::Path = crate::geometry::Shape::to_path(&rect, 0.1);
    scene.fill(
        crate::path::FillRule::NonZero,
        transform,
        brush,
        None,
        &path,
        pick_id,
    );
}

/// [`Measure`] adapter that pads an inner measure with per-edge
/// margins (in pixels). Reported widths include `left + right`;
/// reported heights include `top + bottom`. The inner measure sees
/// the constrained inner width when `height_at` queries it.
///
/// Used by chrome text slots so the layout solver reserves space for
/// the text **plus** its theme-defined margin, rather than shrinking
/// the text area inside an unchanged slot.
pub struct WithMargin {
    inner: Box<dyn Measure>,
    /// Margins in pixels: `(top, right, bottom, left)`.
    pub margins_px: (f64, f64, f64, f64),
}

impl WithMargin {
    /// Wrap `inner` with per-edge px margins.
    pub fn new(inner: Box<dyn Measure>, margins_px: (f64, f64, f64, f64)) -> Self {
        Self { inner, margins_px }
    }
}

impl Measure for WithMargin {
    fn width_hint(&self, dpi: f64) -> WidthHint {
        let (_, r, _, l) = self.margins_px;
        match self.inner.width_hint(dpi) {
            WidthHint::Min(w) => WidthHint::Min(w + l + r),
            WidthHint::NeedsHeight { seed } => WidthHint::NeedsHeight { seed: seed + l + r },
        }
    }

    fn height_at(&self, width: f64, dpi: f64) -> f64 {
        let (t, r, b, l) = self.margins_px;
        let inner_w = (width - l - r).max(0.0);
        self.inner.height_at(inner_w, dpi) + t + b
    }

    fn width_at(&self, height: f64, dpi: f64) -> f64 {
        let (t, r, b, l) = self.margins_px;
        let inner_h = (height - t - b).max(0.0);
        self.inner.width_at(inner_h, dpi) + l + r
    }
}

/// Convenience: draw `run` aligned to the top-left of `rect`. The run's
/// lines are re-broken at `rect`'s width before drawing. All glyphs are
/// tagged with `pick_id`.
pub fn draw_text_in_rect<S: SceneBuilder + ?Sized>(
    scene: &mut S,
    run: &TextRun,
    rect: Rect,
    brush: &Brush,
    pick_id: PickId,
) {
    run.set_max_width((rect.x1 - rect.x0) as f32, HAlign::Start);
    draw_text(
        scene,
        run,
        rect.x0,
        rect.y0,
        brush,
        Affine::IDENTITY,
        pick_id,
    );
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_run_has_finite_min_width() {
        let style = TextStyle::new(16.0);
        let run = TextRun::new("Hello, world!", &style, 96.0);
        assert!(
            run.min_width.is_finite() && run.min_width > 0.0,
            "min width should be positive and finite (got {})",
            run.min_width
        );
    }

    /// Sanity check: a label with no descenders ("men") should reserve
    /// the same vertical space as a label with descenders + tall
    /// ascenders ("jay"). If this fails, `Layout::height()` is glyph-
    /// ink-based and we need an explicit font-metric path.
    #[test]
    fn text_run_height_is_font_metric_not_ink() {
        let style = TextStyle::new(16.0);
        let men = TextRun::new("men", &style, 96.0);
        let jay = TextRun::new("jay", &style, 96.0);
        assert!(
            (men.natural_height() - jay.natural_height()).abs() < 0.01,
            "expected font-metric height (descender always reserved): \
             men.h={}, jay.h={}",
            men.natural_height(),
            jay.natural_height()
        );
    }

    #[test]
    fn text_run_natural_width_is_positive() {
        let style = TextStyle::new(16.0);
        let run = TextRun::new("Hello", &style, 96.0);
        assert!(
            run.natural_width() > 0.0 && run.natural_width().is_finite(),
            "natural_width = {}",
            run.natural_width()
        );
        assert!(run.natural_height() > 0.0);
    }

    #[test]
    fn register_font_bytes_returns_zero_for_garbage() {
        let n = register_font_bytes(b"not-a-font".to_vec());
        assert_eq!(n, 0);
    }

    #[test]
    fn register_font_dir_skips_non_font_files() {
        let dir = std::env::temp_dir().join("hephaestus-font-dir-smoke");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(dir.join("note.txt"), b"hi").expect("write");
        std::fs::write(dir.join("garbage.ttf"), b"not-a-font").expect("write");
        let result = register_font_dir(&dir).expect("scan");
        std::fs::remove_dir_all(&dir).ok();
        // `note.txt` is filtered by extension; `garbage.ttf` is read
        // and contributes zero registered faces (invalid bytes).
        assert_eq!(result, 0);
    }

    #[test]
    fn draw_text_outline_emits_stroked_glyph_run() {
        use crate::brush::Brush;
        use crate::color::Color;
        use crate::geometry::Affine;
        use crate::pick::PickId;
        use crate::scene::recording::{Op, RecordingScene};

        let brush = Brush::Solid(Color::new([0.0, 0.0, 0.0, 1.0]));
        let stroke = crate::stroke::Stroke::new(2.0);
        let style = TextStyle::new(16.0);
        let run = TextRun::new("Hello", &style, 96.0);
        let mut scene = RecordingScene::default();
        draw_text_outline(
            &mut scene,
            &run,
            0.0,
            0.0,
            &brush,
            &stroke,
            Affine::IDENTITY,
            PickId::Skip,
        );
        let stroked = scene
            .ops
            .iter()
            .filter(|op| matches!(op, Op::DrawGlyphs(g) if g.style.is_some()))
            .count();
        assert!(stroked > 0, "expected at least one stroked glyph run");
    }

    #[test]
    fn underline_and_strikethrough_emit_extra_fills() {
        use crate::brush::Brush;
        use crate::color::Color;
        use crate::geometry::Affine;
        use crate::pick::PickId;
        use crate::scene::recording::{Op, RecordingScene};
        let brush = Brush::Solid(Color::new([0.0, 0.0, 0.0, 1.0]));

        let plain = TextStyle::new(16.0);
        let underlined = TextStyle::new(16.0).underline(true);
        let struck = TextStyle::new(16.0).strikethrough(true);
        let both = TextStyle::new(16.0).underline(true).strikethrough(true);

        let count_fills = |s: &TextStyle| -> usize {
            let run = TextRun::new("Hello", s, 96.0);
            let mut scene = RecordingScene::default();
            draw_text(
                &mut scene,
                &run,
                0.0,
                0.0,
                &brush,
                Affine::IDENTITY,
                PickId::Skip,
            );
            scene
                .ops
                .iter()
                .filter(|op| matches!(op, Op::Fill { .. }))
                .count()
        };

        let plain_fills = count_fills(&plain);
        assert_eq!(count_fills(&underlined), plain_fills + 1);
        assert_eq!(count_fills(&struck), plain_fills + 1);
        assert_eq!(count_fills(&both), plain_fills + 2);
    }

    #[test]
    fn tracking_widens_the_layout() {
        let base = TextStyle::new(16.0);
        // 250 / -62.5 per-mille em at 16pt = +4pt / -1pt.
        let loose = TextStyle::new(16.0).tracking(250.0);
        let tight = TextStyle::new(16.0).tracking(-62.5);
        let r_base = TextRun::new("Hello", &base, 96.0).natural_width();
        let r_loose = TextRun::new("Hello", &loose, 96.0).natural_width();
        let r_tight = TextRun::new("Hello", &tight, 96.0).natural_width();
        assert!(
            r_loose > r_base,
            "positive letter spacing should widen: base={r_base}, loose={r_loose}"
        );
        assert!(
            r_tight < r_base,
            "negative letter spacing should narrow: base={r_base}, tight={r_tight}"
        );
    }

    /// Tracking is a fraction of the em, so the same value produces
    /// proportionally more advance at a larger size — which is what
    /// lets a fitted or re-sized label keep its letter spacing looking
    /// the same.
    #[test]
    fn tracking_scales_with_the_font_size() {
        let width_at = |size_pt: f32, tracking: f32| {
            TextRun::new("nnnnn", &TextStyle::new(size_pt).tracking(tracking), 96.0).natural_width()
        };
        let small_added = width_at(10.0, 200.0) - width_at(10.0, 0.0);
        let large_added = width_at(20.0, 200.0) - width_at(20.0, 0.0);
        assert!(small_added > 0.0, "tracking should widen: {small_added}");
        assert!(
            (large_added / small_added - 2.0).abs() < 0.05,
            "doubling the size should double the added advance: {small_added} → {large_added}"
        );
    }

    #[test]
    fn text_run_height_grows_when_wrapped() {
        let style = TextStyle::new(16.0);
        let run = TextRun::new(
            "Lorem ipsum dolor sit amet, consectetur adipiscing elit, \
             sed do eiusmod tempor incididunt ut labore et dolore magna aliqua.",
            &style,
            96.0,
        );
        let tall = run.height_at(60.0, 96.0);
        let short = run.height_at(2000.0, 96.0);
        assert!(
            tall > short,
            "wrapping at 60px should be taller than at 2000px (got tall={tall}, short={short})"
        );
    }

    #[test]
    fn text_run_measure_via_composition_slot() {
        use crate::composition::{Patch, Slot};
        use crate::layout::Cell;

        let style = TextStyle::new(20.0);
        let p = Patch::new("p")
            .slot(
                Slot::AxisLeft,
                Cell::measured(TextRun::new("8888", &style, 96.0)),
            )
            .slot(Slot::Panel, Cell::empty());
        let layout = p.solve(crate::geometry::Size::new(400.0, 200.0), 96.0);
        let panel = layout.get("p", Slot::Panel).unwrap();
        // We don't pin a specific axis width (font-dependent), but it must
        // be positive and leave room for the panel.
        assert!(panel.x0 > 0.0, "axis should consume some width");
        assert!(
            panel.x1 > panel.x0,
            "panel should still have positive width"
        );
    }

    #[test]
    fn glyph_marker_returns_finite_em_metrics() {
        use crate::shape::ShapeKind;
        let style = TextStyle::new(16.0);
        let shape = glyph_marker("A", &style);
        match shape.kind() {
            ShapeKind::Glyph {
                glyph_id,
                em_bbox,
                em_origin,
                ..
            } => {
                assert!(glyph_id > 0, "expected a non-zero glyph id for 'A'");
                assert!(em_bbox.width() > 0.0 && em_bbox.width().is_finite());
                assert!(em_bbox.height() > 0.0 && em_bbox.height().is_finite());
                assert!(em_origin.x.is_finite() && em_origin.y.is_finite());
                // The probe shapes 'A' at 64 px; em-space dimensions
                // should be roughly < 2 ems (sane font metrics).
                assert!(em_bbox.height() < 2.5, "em height = {}", em_bbox.height());
            }
            _ => panic!("expected glyph variant"),
        }
    }

    #[test]
    fn glyph_marker_anchor_default_is_back_edge() {
        let style = TextStyle::new(16.0);
        let shape = glyph_marker("A", &style);
        let a = shape.anchor();
        assert_eq!(a.x, -0.5);
        assert_eq!(a.y, 0.0);
    }

    #[test]
    #[should_panic(expected = "shaped to 2 glyphs")]
    fn glyph_marker_panics_on_non_ligated_sequence() {
        let style = TextStyle::new(16.0);
        // "AB" is two separate letters; no font ligates this. Should
        // panic so the caller can't accidentally register a multi-glyph
        // marker.
        let _ = glyph_marker("AB", &style);
    }

    /// The property the whole editable-text path rests on: every glyph
    /// run must be able to name the source substring it covers, and the
    /// substrings must reassemble into the string that was shaped.
    ///
    /// Parley keeps the glyph-run split point private, so
    /// `text_range_of_run` reconstructs it by replaying parley's own
    /// cluster walk. That makes this test a pin on parley's internals as
    /// much as on our arithmetic — if an upgrade changes the iteration,
    /// this is what says so.
    #[test]
    fn every_glyph_run_reports_the_text_it_was_shaped_from() {
        use crate::brush::Brush;
        use crate::color::Color;
        use crate::geometry::Affine;
        use crate::pick::PickId;
        use crate::scene::recording::{Op, RecordingScene};

        fn collected(text: &str, max_width: Option<f32>) -> String {
            let style = TextStyle::new(12.0);
            let run = TextRun::new(text, &style, 96.0);
            if let Some(w) = max_width {
                run.set_max_width(w, HAlign::Start);
            }
            let mut scene = RecordingScene::new();
            let brush = Brush::Solid(Color::BLACK);
            draw_text(
                &mut scene,
                &run,
                0.0,
                0.0,
                &brush,
                Affine::IDENTITY,
                PickId::Skip,
            );
            scene
                .ops
                .iter()
                .filter_map(|op| match op {
                    Op::DrawGlyphs(r) => Some(r),
                    _ => None,
                })
                .map(|r| {
                    r.source
                        .as_ref()
                        .map(|s| s.text.as_str())
                        .expect("every run shaped from a TextRun knows its source")
                })
                .collect()
        }

        // Ligature candidates, kerning pairs, combining marks, and three
        // scripts where shaping substitutes or reorders — the cases a
        // reverse-cmap approach would get wrong.
        for text in [
            "Hello, world",
            "office finfluent",
            "AV To Wa",
            "naïve café Ünicode",
            "日本語のラベル",
            "العربية",
            "हिन्दी",
            "mixed العربية and latin",
            "0.25  1.50  2.75",
        ] {
            assert_eq!(collected(text, None), text, "single line: {text:?}");
        }

        // Wrapped text re-scopes runs per line, which is a separate path
        // through the cursor.
        let long = "The quick brown fox jumps over the lazy dog near the riverbank";
        let squash = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
        assert_eq!(
            squash(&collected(long, Some(80.0))),
            squash(long),
            "wrapped over several lines"
        );
    }

    /// An outline pass and the fill pass that follows it are one piece
    /// of text, not two stacked copies. A backend that emits text as
    /// text has to be able to tell, or editing the visible copy leaves
    /// the outline behind still spelling the old string.
    #[test]
    fn the_outline_pass_and_the_fill_pass_share_a_group() {
        use crate::brush::Brush;
        use crate::color::Color;
        use crate::geometry::Affine;
        use crate::pick::PickId;
        use crate::scene::recording::{Op, RecordingScene};
        use crate::stroke::Stroke;

        let style = TextStyle::new(12.0);
        let run = TextRun::new("outlined", &style, 96.0);
        let brush = Brush::Solid(Color::BLACK);
        let stroke = Stroke::new(2.0);
        let mut scene = RecordingScene::new();
        let at = Affine::translate((3.0, 4.0));
        draw_text_outline(
            &mut scene,
            &run,
            7.0,
            11.0,
            &brush,
            &stroke,
            at,
            PickId::Skip,
        );
        draw_text(&mut scene, &run, 7.0, 11.0, &brush, at, PickId::Skip);

        let runs: Vec<_> = scene
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::DrawGlyphs(r) => Some(r),
                _ => None,
            })
            .collect();
        assert_eq!(runs.len(), 2, "one stroked run and one filled run");
        let (stroked, filled) = (runs[0], runs[1]);
        assert!(stroked.style.is_some() && filled.style.is_none());
        let a = stroked.source.as_ref().expect("stroke pass carries source");
        let b = filled.source.as_ref().expect("fill pass carries source");
        assert_eq!(a.group, b.group, "the two passes must agree on the block");
        assert_eq!(a.text, b.text);

        // A different placement of the same run is a different block.
        let mut elsewhere = RecordingScene::new();
        draw_text(&mut elsewhere, &run, 9.0, 11.0, &brush, at, PickId::Skip);
        let c = match &elsewhere.ops[0] {
            Op::DrawGlyphs(r) => r.source.as_ref().expect("source"),
            _ => panic!("expected glyphs"),
        };
        assert_ne!(b.group, c.group, "a second placement is a second block");
    }
}
