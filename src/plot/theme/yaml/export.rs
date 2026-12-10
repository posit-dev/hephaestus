//! Theme → YAML export: [`export_theme`] (full, self-contained,
//! sealed `complete: true`), [`export_theme_diff`] (a sparse overlay
//! emitted with `extends`) and [`export_theme_part`] (a sparse part
//! document), per the "Export" note in `docs/theme-yaml.md`.
//!
//! All shapes load back through [`super::load_theme`] /
//! [`super::load_theme_part`]; a full export of a theme built from a
//! built-in variant round-trips to an equal `Theme`, and a diff
//! round-trips the tweaks a GUI editor makes.
//! Emission is in canonical key order with the default-theme
//! serialization in the spec as the layout reference. Three losses
//! are inherent to the format, not the exporter:
//!
//! - Concrete colors emit as 8-bit hex; a `Color` that isn't exactly
//!   8-bit representable quantizes on re-load (the default palette's
//!   `accent` is the one such color in the built-ins).
//! - A cleared *field* spells `null` (`none` on a color) and loads
//!   back to `None` — with two boundaries, both fields that merge
//!   rather than replace on load: a `RectElement`'s per-side border
//!   arrays (a set array replaces wholesale and round-trips; clearing
//!   the whole array has no spelling) and a `FontSpec`'s feature /
//!   variation lists (per-tag merge, so removing a tag the base sets
//!   has no spelling).
//! - Comments are not preserved: an export regenerates the file from
//!   the resolved values.

use std::sync::Arc;

use super::super::geom::{
    ImageDefaults, LineDefaults, ShapeDefaults, TextDefaults, TextFitDefaults,
};
use super::super::table::{RegionRules, TableCellTheme, TableHeading, TableRules, TableTheme};
use super::super::{
    AlignTo, Alternating, AxisTheme, Element, FontFamily, FontSpec, FontStyle, FontWidth,
    GeomTheme, HAlign, LegendTheme, Length, LineElement, LineStyle, Margin, MarginPart, Palette,
    PerAxis, PerChannel, RectElement, Rotation, Sided, TextElement, Theme, ThemeColor,
    TitleLocation, VAlign,
};
use super::super::{PalettePart, ThemePart};
use crate::brush::Sampling;
use crate::color::{Color, ColorSpace};
use crate::plot::geom::ImageFit;
use crate::stroke::{Cap, Join};
use crate::style_vocab::{LengthAnchor, LinetypeStep};
use crate::text::rich::length::{LengthSpec, LineHeightSpec, RichMargin, StyleField};
use crate::text::rich::{Direction as RichDirection, RichTextStyleSheet, StyleDelta};

/// Serialize `theme` as a self-contained YAML theme document: every
/// slot spelled out, sealed with `complete: true` rather than an
/// `extends`. This is the shape a GUI theme editor writes for
/// round-tripping — loading the output merges over [`Theme::null`],
/// which the full spelling reproduces exactly.
pub fn export_theme(theme: &Theme) -> String {
    let mut w = Writer::new();
    w.scalar("api_version", super::API_VERSION);
    w.scalar("complete", "true");
    let base = Theme::default();
    emit_theme(&mut w, theme, &base, true);
    w.out
}

/// Serialize a theme part as a sparse YAML document: what the part
/// states, nothing more — no `extends`, no `complete`. Loading the
/// output hands back an equivalent part.
///
/// Three target-relative states do not survive the round trip:
/// `inherit` slot spellings and field clears (`null` / `none`), which
/// say something about a base the part cannot see — over the null
/// theme they are no-ops — and legend-variant removals, which are
/// no-ops there for the same reason. Explicit zeroed margins inside
/// sub-theme sections (`table` paddings, `legend` margins) share the
/// limitation.
pub fn export_theme_part(part: &ThemePart) -> String {
    let mut w = Writer::new();
    w.scalar("api_version", super::API_VERSION);
    let mut first = true;
    if let Some(palette) = &part.palette {
        w.section(&mut first, |w| emit_palette_part(w, palette));
    }
    // The root margins come from the part itself, where explicitly
    // zeroed sides survive.
    if part.margin.is_some() || part.padding.is_some() {
        w.section(&mut first, |w| {
            if let Some(margin) = &part.margin {
                w.scalar("margin", &fmt_margin_part(*margin));
            }
            if let Some(padding) = &part.padding {
                w.scalar("padding", &fmt_margin_part(*padding));
            }
        });
    }
    // What remains materializes over the null theme and diffs against
    // it: anything the part sets lands in the document.
    let full = Theme::null().merge(part);
    let null = Theme::null();
    emit_theme_with(
        &mut w,
        &full,
        &null,
        false,
        false,
        false,
        part.rich_text.as_ref(),
    );
    w.out
}

/// The palette block of a part: anchors the part sets, named entries
/// as definitions, removals spelled `none`.
fn emit_palette_part(w: &mut Writer, part: &PalettePart) {
    let opened = w.open_map("palette");
    if let Some(paper) = part.paper {
        w.scalar("paper", &format!("\"{}\"", fmt_hex(&paper)));
    }
    if let Some(ink) = part.ink {
        w.scalar("ink", &format!("\"{}\"", fmt_hex(&ink)));
    }
    if let Some(accent) = part.accent {
        w.scalar("accent", &format!("\"{}\"", fmt_hex(&accent)));
    }
    let named_opened = w.open_map("named");
    for (name, def) in &part.named {
        match def {
            Some(color) => w.scalar(&yaml_str(name), &color_str(color)),
            None => w.scalar(&yaml_str(name), "none"),
        }
    }
    w.close_map("named", named_opened, Empty::Omit);
    w.close_map("palette", opened, Empty::Omit);
}

/// Serialize the difference between `theme` and `base` as a sparse
/// overlay document opening with `extends: <extends>`. `extends`
/// names the base the way the loader resolves it — a built-in
/// variant name or a file path. Only fields differing from `base`
/// are emitted: a GUI editor whose user started from `bw` and moved
/// two sliders writes a two-slider file.
pub fn export_theme_diff(theme: &Theme, base: &Theme, extends: &str) -> String {
    let mut w = Writer::new();
    w.scalar("api_version", super::API_VERSION);
    w.scalar("extends", &yaml_str(extends));
    emit_theme(&mut w, theme, base, false);
    w.out
}

/// Whether a map that ends up with no entries is dropped or spelled
/// `{}` (an empty map is meaningful for a `Set` slot or an
/// all-defaults layer, noise for a diff section).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Empty {
    Omit,
    Emit,
}

/// The YAML writer: indented lines appended to a buffer, with a
/// mark/rollback pair for maps whose contents turn out empty.
struct Writer {
    out: String,
    indent: usize,
}

impl Writer {
    fn new() -> Self {
        Self {
            out: String::new(),
            indent: 0,
        }
    }

    /// The buffer length, for [`Self::close_map`]'s rollback.
    fn mark(&self) -> usize {
        self.out.len()
    }

    /// One line at the current indentation.
    fn line(&mut self, text: &str) {
        for _ in 0..self.indent {
            self.out.push_str("  ");
        }
        self.out.push_str(text);
        self.out.push('\n');
    }

    /// A `key: value` line.
    fn scalar(&mut self, key: &str, value: &str) {
        self.line(&format!("{key}: {value}"));
    }

    /// Open a nested map under `key`; the returned marks go to
    /// [`Self::close_map`].
    fn open_map(&mut self, key: &str) -> (usize, usize) {
        let mark = self.mark();
        self.line(&format!("{key}:"));
        self.indent += 1;
        (mark, self.out.len())
    }

    /// Close a map opened by [`Self::open_map`]. Nothing emitted
    /// inside rolls the key back and either drops the key or spells
    /// `key: {}`.
    fn close_map(&mut self, key: &str, opened: (usize, usize), empty: Empty) {
        self.indent -= 1;
        if self.out.len() == opened.1 {
            self.out.truncate(opened.0);
            if matches!(empty, Empty::Emit) {
                self.scalar(key, "{}");
            }
        }
    }

    /// Run `f` as one top-level section, separating it from the
    /// previous section with a blank line when it emitted anything.
    fn section(&mut self, first: &mut bool, f: impl FnOnce(&mut Self)) {
        let mark = self.mark();
        f(self);
        if self.out.len() != mark {
            if !*first {
                self.out.insert(mark, '\n');
            }
            *first = false;
        }
    }
}

/// An `f64` in its shortest round-trip spelling, with `-0` normalized.
fn fmt_num(v: f64) -> String {
    if v == 0.0 {
        "0".to_string()
    } else {
        format!("{v}")
    }
}

/// An `f32` in its shortest round-trip spelling (shortest for `f32`
/// parses back through `f64` exactly).
fn fmt_num32(v: f32) -> String {
    if v == 0.0 {
        "0".to_string()
    } else {
        format!("{v}")
    }
}

/// A plain YAML scalar for `s`, double-quoted when the content would
/// otherwise misparse: indicator characters, `: `, a comment start,
/// a YAML bool / null word, or a number lookalike. Flow indicators
/// (`,[]{}`) quote anywhere in the string, not just at the start —
/// this is also what emits the entries of inline lists, where they
/// would split the value.
fn yaml_str(s: &str) -> String {
    let bare_ok = !s.is_empty()
        && !s.starts_with(|c: char| "#*&!|>%@`\"'?,[]{}".contains(c))
        && !s.contains(['[', ']', '{', '}', ','])
        && !s.contains(": ")
        && !s.contains(" #")
        && s.trim() == s
        && !matches!(
            s,
            "true" | "false" | "null" | "yes" | "no" | "on" | "off" | "~"
        )
        && s.parse::<f64>().is_err();
    if bare_ok {
        s.to_string()
    } else {
        let escaped = s.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{escaped}\"")
    }
}

/// A color expression scalar — quoted when it holds a `#` (hex), the
/// one character a block-context plain scalar cannot start with.
fn color_str(color: &ThemeColor) -> String {
    let s = fmt_color(color);
    if s.contains('#') {
        format!("\"{s}\"")
    } else {
        s
    }
}

/// A `ThemeColor` in the color grammar: anchors and named entries as
/// bare words, `mix` / `alpha` / `named` calls, hex for `Fixed`.
fn fmt_color(color: &ThemeColor) -> String {
    match color {
        ThemeColor::Paper => "paper".to_string(),
        ThemeColor::Ink => "ink".to_string(),
        ThemeColor::Accent => "accent".to_string(),
        ThemeColor::Named(name) => {
            // Anchor and keyword words shadow a named entry at parse
            // time; those spell with the explicit function.
            if matches!(
                name.as_str(),
                "paper" | "ink" | "accent" | "none" | "mix" | "alpha" | "named"
            ) {
                format!("named({name})")
            } else {
                name.clone()
            }
        }
        ThemeColor::Fixed(c) => fmt_hex(c),
        ThemeColor::Mix(a, b, t, space) => {
            let mut s = format!("mix({}, {}, {}", fmt_color(a), fmt_color(b), fmt_num(*t));
            if matches!(space, ColorSpace::Oklab) {
                s.push_str(", oklab");
            }
            s.push(')');
            s
        }
        ThemeColor::Alpha(inner, a) => format!("alpha({}, {})", fmt_color(inner), fmt_num32(*a)),
    }
}

/// A concrete color as 8-bit hex — `#rrggbb`, or `#rrggbbaa` when
/// the alpha channel isn't opaque.
fn fmt_hex(c: &Color) -> String {
    let byte = |x: f32| (x.clamp(0.0, 1.0) * 255.0).round() as u8;
    let [r, g, b, a] = c.components;
    if byte(a) == 255 {
        format!("#{:02x}{:02x}{:02x}", byte(r), byte(g), byte(b))
    } else {
        format!(
            "#{:02x}{:02x}{:02x}{:02x}",
            byte(r),
            byte(g),
            byte(b),
            byte(a)
        )
    }
}

/// The YAML name of a root anchor, as the length grammar spells it.
fn anchor_name(a: LengthAnchor) -> &'static str {
    match a {
        LengthAnchor::TextSize => "text.size",
        LengthAnchor::TextLineheight => "text.lineheight",
        LengthAnchor::LineWidth => "line.width",
    }
}

/// A theme `Length`: `Npt` absolute, `Nx` relative, an anchored
/// reference (`text.size`, `0.5 * line.width`), bare `0` for a zero of
/// either unit (zero needs no unit).
fn fmt_length(l: Length) -> String {
    match l {
        Length::Abs(0.0) => "0".to_string(),
        Length::Abs(v) => format!("{}pt", fmt_num(v)),
        Length::Rel(m) => format!("{}x", fmt_num(m)),
        Length::Anchored(a, 1.0) => anchor_name(a).to_string(),
        Length::Anchored(a, m) => format!("{} * {}", fmt_num(m), anchor_name(a)),
    }
}

/// A rich-text `LengthSpec`, marquee's four-way model.
fn fmt_length_spec(l: LengthSpec) -> String {
    match l {
        LengthSpec::Pt(v) => format!("{}pt", fmt_num(v)),
        LengthSpec::Relative(m) => format!("{}x", fmt_num(m)),
        LengthSpec::Em(m) => format!("{}em", fmt_num(m)),
        LengthSpec::Rem(m) => format!("{}rem", fmt_num(m)),
    }
}

/// A rich-text `LineHeightSpec`: a bare multiplier, `Npt` or `Nx`.
fn fmt_lineheight_spec(l: LineHeightSpec) -> String {
    match l {
        LineHeightSpec::Mult(m) => fmt_num(m),
        LineHeightSpec::Relative(m) => format!("{}x", fmt_num(m)),
        LineHeightSpec::Pt(v) => format!("{}pt", fmt_num(v)),
    }
}

/// The CSS margin shorthand for four sides, collapsing to the
/// shortest equivalent form.
fn sides_shorthand<T: PartialEq>(sides: [&T; 4], one: impl Fn(&T) -> String) -> String {
    let [t, r, b, l] = sides;
    if t == b && r == l {
        if t == r {
            one(t)
        } else {
            format!("[{}, {}]", one(t), one(r))
        }
    } else if r == l {
        format!("[{}, {}, {}]", one(t), one(r), one(b))
    } else {
        format!("[{}, {}, {}, {}]", one(t), one(r), one(b), one(l))
    }
}

/// A concrete `Margin` as the shortest shorthand.
fn fmt_margin(m: Margin) -> String {
    sides_shorthand([&m.top, &m.right, &m.bottom, &m.left], |l| fmt_length(*l))
}

/// A `MarginPart` as the shortest shorthand; unset sides spell
/// `inherit`, which forces the four-entry form.
fn fmt_margin_part(p: MarginPart) -> String {
    let side = |s: Option<Length>| s.map(fmt_length).unwrap_or_else(|| "inherit".to_string());
    let all = [p.top, p.right, p.bottom, p.left];
    if all.iter().all(Option::is_some) {
        let v = |s: Option<Length>| s.unwrap();
        sides_shorthand([&v(p.top), &v(p.right), &v(p.bottom), &v(p.left)], |l| {
            fmt_length(*l)
        })
    } else {
        format!(
            "[{}, {}, {}, {}]",
            side(p.top),
            side(p.right),
            side(p.bottom),
            side(p.left)
        )
    }
}

/// A concrete `RichMargin` as the shortest shorthand.
fn fmt_rich_margin(m: RichMargin) -> String {
    sides_shorthand([&m.top, &m.right, &m.bottom, &m.left], |l| {
        fmt_length_spec(*l)
    })
}

/// The word for a named linetype when `steps` matches one, else the
/// step list: a plain alternating `[dash, gap, …]` when the pattern
/// allows, or a block sequence of step maps.
fn emit_linetype(w: &mut Writer, key: &str, steps: &Arc<[LinetypeStep]>) {
    if let Some(inline) = linetype_inline(steps) {
        w.scalar(key, &inline);
        return;
    }
    // A pattern with marker steps or non-alternating runs spells as
    // a block sequence of step maps.
    w.line(&format!("{key}:"));
    w.indent += 1;
    for step in steps.iter() {
        match step {
            LinetypeStep::Dash(v) => w.line(&format!("- dash: {}", fmt_num(*v))),
            LinetypeStep::Gap(v) => w.line(&format!("- gap: {}", fmt_num(*v))),
            LinetypeStep::Marker(name) => w.line(&format!("- marker: {}", yaml_str(name))),
        }
    }
    w.indent -= 1;
}

/// The inline spelling for `steps` — the `solid` word, a named
/// pattern, or a `[dash, gap, …]` sequence — or `None` when the
/// pattern has marker steps or non-alternating runs, which only the
/// block-sequence form expresses.
fn linetype_inline(steps: &Arc<[LinetypeStep]>) -> Option<String> {
    if steps.is_empty() {
        return Some("solid".to_string());
    }
    if let Some(word) = linetype_word(steps) {
        return Some(word.to_string());
    }
    let plain = steps
        .iter()
        .enumerate()
        .all(|(i, s)| matches!(s, LinetypeStep::Dash(_)) == (i % 2 == 0));
    if !plain {
        return None;
    }
    let parts: Vec<String> = steps
        .iter()
        .map(|s| match s {
            LinetypeStep::Dash(v) | LinetypeStep::Gap(v) => fmt_num(*v),
            LinetypeStep::Marker(_) => unreachable!(),
        })
        .collect();
    Some(format!("[{}]", parts.join(", ")))
}

/// The YAML word for a generic family category — the same spelling
/// the loader's `family_entry` accepts.
fn generic_family_word(kind: crate::style_vocab::GenericFamilyKind) -> &'static str {
    use crate::style_vocab::GenericFamilyKind;
    match kind {
        GenericFamilyKind::Serif => "serif",
        GenericFamilyKind::SansSerif => "sans-serif",
        GenericFamilyKind::Mono => "mono",
        GenericFamilyKind::Cursive => "cursive",
        GenericFamilyKind::Fantasy => "fantasy",
        GenericFamilyKind::SystemUi => "system-ui",
    }
}

/// The named-pattern word for `steps`, when it matches one.
fn linetype_word(steps: &Arc<[LinetypeStep]>) -> Option<&'static str> {
    let named: &[(&str, Arc<[LinetypeStep]>)] = &[
        ("dashed", crate::linetype::dashed()),
        ("dotted", crate::linetype::dotted()),
        ("dashdot", crate::linetype::dashdot()),
    ];
    named
        .iter()
        .find(|(_, table)| steps.as_ref() == table.as_ref())
        .map(|(name, _)| *name)
}

// ─── Enum words ────────────────────────────────────────────────────

fn halign_name(v: HAlign) -> &'static str {
    match v {
        HAlign::Start => "start",
        HAlign::Center => "center",
        HAlign::End => "end",
        HAlign::Justify => "justify",
    }
}

fn valign_name(v: VAlign) -> &'static str {
    match v {
        VAlign::Top => "top",
        VAlign::Middle => "middle",
        VAlign::Baseline => "baseline",
        VAlign::Bottom => "bottom",
    }
}

fn cap_name(v: Cap) -> &'static str {
    match v {
        Cap::Butt => "butt",
        Cap::Round => "round",
        Cap::Square => "square",
    }
}

fn join_name(v: Join) -> &'static str {
    match v {
        Join::Miter => "miter",
        Join::Round => "round",
        Join::Bevel => "bevel",
    }
}

fn line_style_name(v: LineStyle) -> &'static str {
    match v {
        LineStyle::Single => "single",
        LineStyle::Double => "double",
    }
}

fn title_location_name(v: TitleLocation) -> &'static str {
    match v {
        TitleLocation::Outside => "outside",
        TitleLocation::Inside => "inside",
    }
}

fn align_to_name(v: AlignTo) -> &'static str {
    match v {
        AlignTo::Panel => "panel",
        AlignTo::Edge => "edge",
    }
}

fn fit_name(v: ImageFit) -> &'static str {
    match v {
        ImageFit::Stretch => "stretch",
        ImageFit::Cover => "cover",
        ImageFit::Contain => "contain",
    }
}

fn sampling_name(v: Sampling) -> &'static str {
    match v {
        Sampling::Nearest => "nearest",
        Sampling::Bilinear => "bilinear",
    }
}

fn font_width_name(v: FontWidth) -> &'static str {
    match v {
        FontWidth::UltraCondensed => "ultra_condensed",
        FontWidth::ExtraCondensed => "extra_condensed",
        FontWidth::Condensed => "condensed",
        FontWidth::SemiCondensed => "semi_condensed",
        FontWidth::Normal => "normal",
        FontWidth::SemiExpanded => "semi_expanded",
        FontWidth::Expanded => "expanded",
        FontWidth::ExtraExpanded => "extra_expanded",
        FontWidth::UltraExpanded => "ultra_expanded",
    }
}

/// A font weight: a CSS name for the nine standard values, the bare
/// number otherwise.
fn weight_str(w: u16) -> String {
    match w {
        100 => "thin".to_string(),
        200 => "extra_light".to_string(),
        300 => "light".to_string(),
        400 => "regular".to_string(),
        500 => "medium".to_string(),
        600 => "semibold".to_string(),
        700 => "bold".to_string(),
        800 => "extra_bold".to_string(),
        900 => "black".to_string(),
        n => n.to_string(),
    }
}

// ─── Element emission ──────────────────────────────────────────────

/// Should `curr` appear in the output? A field emits when it is set
/// and — in diff mode (`full == false`) — differs from the base's.
/// Rich-text style deltas use this bool form: their fields have no
/// reset spelling (an inexpressible diff falls back to `base: empty`
/// upstream, see [`emit_rich_text`]).
fn field<T: PartialEq>(curr: &Option<T>, base: &Option<T>, full: bool) -> bool {
    curr.is_some() && (full || base != curr)
}

/// Whether a resettable field emits, and how: its value, a reset when
/// cleared against a base that sets it, or nothing.
enum Emit {
    Set,
    Reset,
    Skip,
}

/// The tri-state [`field`] plus the reset case: `None` where the base
/// holds a `Some` spells a reset, in either mode.
fn emit_field<T: PartialEq>(curr: &Option<T>, base: &Option<T>, full: bool) -> Emit {
    match (curr, base) {
        (Some(_), _) if full || curr != base => Emit::Set,
        (None, Some(_)) => Emit::Reset,
        _ => Emit::Skip,
    }
}

impl Writer {
    /// A resettable field: its value when set (a diff emits it only
    /// when it differs from the base's), `null` when cleared against
    /// a base that sets it.
    fn opt_field<T: PartialEq>(
        &mut self,
        key: &str,
        curr: &Option<T>,
        base: &Option<T>,
        full: bool,
        fmt: impl FnOnce(&T) -> String,
    ) {
        match emit_field(curr, base, full) {
            Emit::Set => self.scalar(key, &fmt(curr.as_ref().unwrap())),
            Emit::Reset => self.scalar(key, "null"),
            Emit::Skip => {}
        }
    }

    /// A resettable color field — `none`, the explicit no-color, is
    /// the color spelling of a reset.
    fn color_field(
        &mut self,
        key: &str,
        curr: &Option<ThemeColor>,
        base: &Option<ThemeColor>,
        full: bool,
    ) {
        match emit_field(curr, base, full) {
            Emit::Set => self.scalar(key, &color_str(curr.as_ref().unwrap())),
            Emit::Reset => self.scalar(key, "none"),
            Emit::Skip => {}
        }
    }
}

/// The sides of `curr` differing from `base`'s, as a `MarginPart` —
/// `None` when nothing differs.
fn margin_part_diff(curr: &MarginPart, base: &MarginPart, full: bool) -> Option<MarginPart> {
    let side = |c: Option<Length>, b: Option<Length>| match c {
        Some(v) if full || Some(v) != b => Some(v),
        _ => None,
    };
    let part = MarginPart {
        top: side(curr.top, base.top),
        right: side(curr.right, base.right),
        bottom: side(curr.bottom, base.bottom),
        left: side(curr.left, base.left),
    };
    (!part.is_empty()).then_some(part)
}

/// A `FontSpec` map's entries. The feature / variation lists merge
/// per tag on load, so they emit only their contents — an emptied
/// list against a non-empty base has no spelling.
fn emit_font_spec(w: &mut Writer, spec: &FontSpec, base: &FontSpec, full: bool) {
    w.opt_field(
        "family",
        &spec.family,
        &base.family,
        full,
        |family| match family {
            FontFamily::Named(names) => {
                let parts: Vec<String> = names.iter().map(|n| yaml_str(n)).collect();
                format!("[{}]", parts.join(", "))
            }
            FontFamily::Chain(entries) => {
                let parts: Vec<String> = entries
                    .iter()
                    .map(|e| match e {
                        crate::style_vocab::FontFamilyEntry::Named(n) => yaml_str(n),
                        crate::style_vocab::FontFamilyEntry::Generic(kind) => {
                            generic_family_word(*kind).to_string()
                        }
                    })
                    .collect();
                format!("[{}]", parts.join(", "))
            }
            FontFamily::Serif => "serif".to_string(),
            FontFamily::SansSerif => "sans-serif".to_string(),
            FontFamily::Mono => "mono".to_string(),
            FontFamily::Cursive => "cursive".to_string(),
            FontFamily::Fantasy => "fantasy".to_string(),
            FontFamily::SystemUi => "system-ui".to_string(),
        },
    );
    w.opt_field("weight", &spec.weight, &base.weight, full, |weight| {
        weight_str(weight.0)
    });
    w.opt_field("width", &spec.width, &base.width, full, |width| {
        font_width_name(*width).to_string()
    });
    w.opt_field(
        "style",
        &spec.style,
        &base.style,
        full,
        |style| match style {
            FontStyle::Normal => "normal".to_string(),
            FontStyle::Italic => "italic".to_string(),
            FontStyle::Oblique(deg) => format!("{{ oblique: {} }}", fmt_num32(*deg)),
        },
    );
    if (full || spec.features != base.features) && !spec.features.is_empty() {
        let parts: Vec<String> = spec
            .features
            .iter()
            .map(|f| {
                let tag = String::from_utf8_lossy(&f.tag);
                let value = match f.value {
                    0 => "false".to_string(),
                    1 => "true".to_string(),
                    n => n.to_string(),
                };
                format!("{tag}: {value}")
            })
            .collect();
        w.scalar("features", &format!("{{ {} }}", parts.join(", ")));
    }
    if (full || spec.variations != base.variations) && !spec.variations.is_empty() {
        let parts: Vec<String> = spec
            .variations
            .iter()
            .map(|v| {
                let tag = String::from_utf8_lossy(&v.tag);
                format!("{tag}: {}", fmt_num32(v.value))
            })
            .collect();
        w.scalar("variations", &format!("{{ {} }}", parts.join(", ")));
    }
}

/// A `TextElement` map's entries.
fn emit_text_element(w: &mut Writer, el: &TextElement, base: &TextElement, full: bool) {
    // An empty font spec emits nothing — `font: {}` is noise — unless
    // the base's holds fields the empty spec resets.
    let font_needed = if full {
        el.font != FontSpec::default() || base.font != FontSpec::default()
    } else {
        el.font != base.font
    };
    if font_needed {
        let opened = w.open_map("font");
        emit_font_spec(w, &el.font, &base.font, full);
        w.close_map("font", opened, Empty::Omit);
    }
    w.color_field("color", &el.color, &base.color, full);
    w.opt_field("size", &el.size_pt, &base.size_pt, full, |l| fmt_length(*l));
    w.opt_field("align", &el.align, &base.align, full, |a| {
        halign_name(*a).to_string()
    });
    w.opt_field("valign", &el.valign, &base.valign, full, |v| {
        valign_name(*v).to_string()
    });
    w.opt_field("angle", &el.angle, &base.angle, full, |a| match a {
        Rotation::Degrees(d) => fmt_num32(*d),
        Rotation::Along => "along".to_string(),
        Rotation::Across => "across".to_string(),
    });
    w.opt_field("lineheight", &el.lineheight, &base.lineheight, full, |l| {
        fmt_length(*l)
    });
    w.opt_field("tracking", &el.tracking, &base.tracking, full, |l| {
        fmt_length(*l)
    });
    w.opt_field("underline", &el.underline, &base.underline, full, |b| {
        b.to_string()
    });
    w.opt_field(
        "strikethrough",
        &el.strikethrough,
        &base.strikethrough,
        full,
        |b| b.to_string(),
    );
    match emit_field(&el.margin, &base.margin, full) {
        Emit::Set => {
            let part = el.margin.as_ref().unwrap();
            let empty = MarginPart::default();
            let base_part = base.margin.as_ref().unwrap_or(&empty);
            if let Some(diff) = margin_part_diff(part, base_part, full) {
                w.scalar("margin", &fmt_margin_part(diff));
            }
        }
        Emit::Reset => w.scalar("margin", "null"),
        Emit::Skip => {}
    }
    w.color_field("text_stroke", &el.text_stroke, &base.text_stroke, full);
    w.opt_field(
        "text_linewidth",
        &el.text_linewidth_pt,
        &base.text_linewidth_pt,
        full,
        |l| fmt_length(*l),
    );
    w.opt_field("markdown", &el.markdown, &base.markdown, full, |b| {
        b.to_string()
    });
}

/// A `LineElement` map's entries.
fn emit_line_element(w: &mut Writer, el: &LineElement, base: &LineElement, full: bool) {
    w.color_field("color", &el.color, &base.color, full);
    w.opt_field("width", &el.linewidth_pt, &base.linewidth_pt, full, |l| {
        fmt_length(*l)
    });
    match emit_field(&el.linetype, &base.linetype, full) {
        Emit::Set => emit_linetype(w, "linetype", el.linetype.as_ref().unwrap()),
        Emit::Reset => w.scalar("linetype", "null"),
        Emit::Skip => {}
    }
    w.opt_field("style", &el.style, &base.style, full, |s| {
        line_style_name(*s).to_string()
    });
    w.opt_field("cap", &el.cap, &base.cap, full, |c| {
        cap_name(*c).to_string()
    });
    w.opt_field("join", &el.join, &base.join, full, |j| {
        join_name(*j).to_string()
    });
}

/// A `RectElement` map's entries, including the per-side `sides`
/// block when any border array is set. The border arrays replace
/// wholesale on load, so a *set* array round-trips exactly and needs
/// no per-side reset; clearing the whole array has no spelling.
fn emit_rect_element(w: &mut Writer, el: &RectElement, base: &RectElement, full: bool) {
    w.color_field("fill", &el.fill, &base.fill, full);
    w.color_field("color", &el.color, &base.color, full);
    w.opt_field("width", &el.linewidth_pt, &base.linewidth_pt, full, |l| {
        fmt_length(*l)
    });
    match emit_field(&el.linetype, &base.linetype, full) {
        Emit::Set => emit_linetype(w, "linetype", el.linetype.as_ref().unwrap()),
        Emit::Reset => w.scalar("linetype", "null"),
        Emit::Skip => {}
    }
    w.opt_field("style", &el.style, &base.style, full, |s| {
        line_style_name(*s).to_string()
    });
    w.opt_field(
        "corner_radius",
        &el.corner_radius,
        &base.corner_radius,
        full,
        |l| fmt_length(*l),
    );
    let sides_differ = full
        || el.border_widths_pt != base.border_widths_pt
        || el.border_colors != base.border_colors
        || el.border_linetypes != base.border_linetypes
        || el.border_styles != base.border_styles;
    if sides_differ {
        emit_sides_block(w, el);
    }
}

/// The `sides` block of a `RectElement`: per-side maps for the
/// partially-set border arrays, a shorthand for an array set on all
/// four sides.
fn emit_sides_block(w: &mut Writer, el: &RectElement) {
    if el.border_widths_pt.is_none()
        && el.border_colors.is_none()
        && el.border_linetypes.is_none()
        && el.border_styles.is_none()
    {
        return;
    }
    let opened = w.open_map("sides");
    let width_full = el
        .border_widths_pt
        .is_some_and(|a| a.iter().all(Option::is_some));
    let color_full = el
        .border_colors
        .as_ref()
        .is_some_and(|a| a.iter().all(Option::is_some));
    let linetype_full = el
        .border_linetypes
        .as_ref()
        .is_some_and(|a| a.iter().all(Option::is_some));
    let style_full = el
        .border_styles
        .as_ref()
        .is_some_and(|a| a.iter().all(Option::is_some));
    for (i, side) in ["top", "right", "bottom", "left"].iter().enumerate() {
        let width = el.border_widths_pt.and_then(|a| a[i]);
        let color = el.border_colors.as_ref().and_then(|a| a[i].clone());
        let linetype = el.border_linetypes.as_ref().and_then(|a| a[i].clone());
        let style = el.border_styles.as_ref().and_then(|a| a[i]);
        let has = (width.is_some() && !width_full)
            || (color.is_some() && !color_full)
            || (linetype.is_some() && !linetype_full)
            || (style.is_some() && !style_full);
        if has {
            let opened = w.open_map(side);
            if let Some(v) = width.filter(|_| !width_full) {
                w.scalar("width", &fmt_length(v));
            }
            if let Some(c) = color.filter(|_| !color_full) {
                w.scalar("color", &color_str(&c));
            }
            if let Some(l) = linetype.filter(|_| !linetype_full) {
                emit_linetype(w, "linetype", &l);
            }
            if let Some(s) = style.filter(|_| !style_full) {
                w.scalar("style", line_style_name(s));
            }
            w.close_map(side, opened, Empty::Omit);
        }
    }
    if let Some(a) = el.border_widths_pt.filter(|_| width_full) {
        let v = |s: Option<Length>| s.unwrap();
        w.scalar(
            "width",
            &sides_shorthand([&v(a[0]), &v(a[1]), &v(a[2]), &v(a[3])], |l| fmt_length(*l)),
        );
    }
    if let Some(a) = el.border_colors.as_ref().filter(|_| color_full) {
        let v = |s: &Option<ThemeColor>| s.clone().unwrap();
        w.scalar(
            "color",
            &sides_shorthand([&v(&a[0]), &v(&a[1]), &v(&a[2]), &v(&a[3])], |c| {
                color_str(c)
            }),
        );
    }
    if let Some(a) = el.border_linetypes.as_ref().filter(|_| linetype_full) {
        // Dash arrays have no margin-style shorthand; spell one
        // shared named pattern as a scalar, else per side.
        let shared = linetype_word(a[0].as_ref().unwrap()).filter(|word| {
            a.iter()
                .all(|s| linetype_word(s.as_ref().unwrap()) == Some(word))
        });
        match shared {
            Some(word) => w.scalar("linetype", word),
            None => {
                // Differing patterns: one `linetype` per-side
                // shorthand sequence when every pattern has an inline
                // spelling, else per-side maps.
                let inline: Option<Vec<String>> = a
                    .iter()
                    .map(|s| linetype_inline(s.as_ref().unwrap()))
                    .collect();
                match inline {
                    Some(words) if words.iter().all(|s| s == &words[0]) => {
                        // A bare `[dash, gap]` pattern would read as a
                        // per-side shorthand under `sides:`; wrap it as
                        // a one-entry shorthand instead. Words are
                        // unambiguous as a plain scalar.
                        if words[0].starts_with('[') {
                            w.scalar("linetype", &format!("[{}]", words[0]));
                        } else {
                            w.scalar("linetype", &words[0]);
                        }
                    }
                    Some(words) => {
                        w.scalar("linetype", &format!("[{}]", words.join(", ")));
                    }
                    None => {
                        for (i, side) in ["top", "right", "bottom", "left"].iter().enumerate() {
                            let opened = w.open_map(side);
                            emit_linetype(w, "linetype", a[i].as_ref().unwrap());
                            w.close_map(side, opened, Empty::Omit);
                        }
                    }
                }
            }
        }
    }
    if let Some(a) = el.border_styles.as_ref().filter(|_| style_full) {
        let v = |s: &Option<LineStyle>| s.unwrap();
        w.scalar(
            "style",
            &sides_shorthand([&v(&a[0]), &v(&a[1]), &v(&a[2]), &v(&a[3])], |s| {
                line_style_name(*s).to_string()
            }),
        );
    }
    w.close_map("sides", opened, Empty::Omit);
}

// ─── Slots and containers ──────────────────────────────────────────

/// An `Element<T>` slot. `base` is the slot the loader starts from
/// (the diff base's, or `Theme::default()`'s for a full export):
///
/// - `Inherit` spells `inherit` when the base slot is anything else;
///   against an `Inherit` base it is omission, as always.
/// - `Blank` spells `blank`.
/// - `Set` spells a map (`{}` when every field is unset). The map
///   diffs against the base slot's content — or the type's empty
///   default when the base slot carries none, which is what the
///   loader cascades over in that case — so a cleared field spells
///   its reset in either mode.
fn emit_slot<T: PartialEq + Default>(
    w: &mut Writer,
    key: &str,
    slot: &Element<T>,
    base: &Element<T>,
    full: bool,
    emit: impl Fn(&mut Writer, &T, &T, bool),
) {
    if !full && slot == base {
        return;
    }
    match slot {
        Element::Inherit => {
            if !base.is_inherit() {
                w.scalar(key, "inherit");
            }
        }
        Element::Blank => w.scalar(key, "blank"),
        Element::Set(v) => {
            let opened = w.open_map(key);
            let empty;
            let b = match base.as_set() {
                Some(b) => b,
                None => {
                    empty = T::default();
                    &empty
                }
            };
            emit(w, v, b, full || base.as_set().is_none());
            w.close_map(key, opened, Empty::Emit);
        }
    }
}

/// An `AxisTheme`'s entries: the five element slots plus the typed
/// length / location fields.
fn emit_axis_theme(w: &mut Writer, axis: &AxisTheme, base: &AxisTheme, full: bool) {
    emit_slot(
        w,
        "title",
        &axis.title,
        &base.title,
        full,
        emit_text_element,
    );
    emit_slot(w, "text", &axis.text, &base.text, full, emit_text_element);
    emit_slot(w, "line", &axis.line, &base.line, full, emit_line_element);
    emit_slot(
        w,
        "ticks",
        &axis.ticks,
        &base.ticks,
        full,
        emit_line_element,
    );
    emit_slot(
        w,
        "ticks_minor",
        &axis.ticks_minor,
        &base.ticks_minor,
        full,
        emit_line_element,
    );
    for (key, curr, b) in [
        ("tick_length", &axis.tick_length, &base.tick_length),
        (
            "tick_length_minor",
            &axis.tick_length_minor,
            &base.tick_length_minor,
        ),
        ("tick_gap", &axis.tick_gap, &base.tick_gap),
        ("title_gap", &axis.title_gap, &base.title_gap),
    ] {
        w.opt_field(key, curr, b, full, |l| fmt_length(*l));
    }
    w.opt_field(
        "title_location",
        &axis.title_location,
        &base.title_location,
        full,
        |l| title_location_name(*l).to_string(),
    );
    w.opt_field(
        "label_location",
        &axis.label_location,
        &base.label_location,
        full,
        |l| title_location_name(*l).to_string(),
    );
}

/// Whether an `AxisTheme` carries anything — every slot `Inherit`,
/// every typed field `None`.
fn axis_is_empty(axis: &AxisTheme) -> bool {
    *axis == AxisTheme::default()
}

/// The `plot.axis` cascade: `all`, then per-channel maps with their
/// side keys.
fn emit_per_axis(w: &mut Writer, axis: &PerAxis, base: &PerAxis, full: bool) {
    let opened = w.open_map("axis");
    {
        let opened = w.open_map("all");
        emit_axis_theme(w, &axis.all, &base.all, full);
        w.close_map("all", opened, Empty::Emit);
    }
    for (key, ch, sides) in [
        ("x", 0usize, ["bottom", "top"]),
        ("y", 1, ["left", "right"]),
    ] {
        let by_ch = &axis.by_channel[ch];
        let by_cs = &axis.by_channel_side[ch];
        let ch_needed = (full || by_ch != &base.by_channel[ch]) && !axis_is_empty(by_ch);
        let sides_needed =
            (full || by_cs != &base.by_channel_side[ch]) && by_cs.iter().any(|s| !axis_is_empty(s));
        if ch_needed || sides_needed {
            let opened = w.open_map(key);
            if ch_needed {
                emit_axis_theme(w, by_ch, &base.by_channel[ch], full);
            }
            for (si, side) in sides.iter().enumerate() {
                let side_needed = (full || by_cs[si] != base.by_channel_side[ch][si])
                    && !axis_is_empty(&by_cs[si]);
                if side_needed {
                    let opened = w.open_map(side);
                    emit_axis_theme(w, &by_cs[si], &base.by_channel_side[ch][si], full);
                    w.close_map(side, opened, Empty::Emit);
                }
            }
            w.close_map(key, opened, Empty::Omit);
        }
    }
    w.close_map("axis", opened, Empty::Omit);
}

/// A `PerChannel<LineElement>` (the grid levels): `all` plus `x` / `y`.
fn emit_per_channel(
    w: &mut Writer,
    key: &str,
    channel: &PerChannel<LineElement>,
    base: &PerChannel<LineElement>,
    full: bool,
) {
    if !full && channel == base {
        return;
    }
    let opened = w.open_map(key);
    emit_slot(w, "all", &channel.all, &base.all, full, emit_line_element);
    for (key, i) in [("x", 0usize), ("y", 1)] {
        emit_slot(
            w,
            key,
            &channel.by_channel[i],
            &base.by_channel[i],
            full,
            emit_line_element,
        );
    }
    w.close_map(key, opened, Empty::Omit);
}

/// A `Sided<T>` (strip background / text): `all` plus per-channel
/// maps carrying the side keys. `Sided::by_channel` has no spelling
/// in the format — the loader only ever writes `all` and the
/// per-(channel, side) leaves — so only those emit.
fn emit_sided<T: PartialEq + Default>(
    w: &mut Writer,
    key: &str,
    sided: &Sided<T>,
    base: &Sided<T>,
    full: bool,
    emit: impl Fn(&mut Writer, &T, &T, bool) + Copy,
) {
    if !full && sided == base {
        return;
    }
    let opened = w.open_map(key);
    emit_slot(w, "all", &sided.all, &base.all, full, emit);
    for (ckey, ch, sides) in [
        ("x", 0usize, ["bottom", "top"]),
        ("y", 1, ["left", "right"]),
    ] {
        let channel_needed = (full || sided.by_channel_side[ch] != base.by_channel_side[ch])
            && sided.by_channel_side[ch]
                .iter()
                .any(|s| !matches!(s, Element::Inherit));
        if channel_needed {
            let opened = w.open_map(ckey);
            for (si, side) in sides.iter().enumerate() {
                emit_slot(
                    w,
                    side,
                    &sided.by_channel_side[ch][si],
                    &base.by_channel_side[ch][si],
                    full,
                    emit,
                );
            }
            w.close_map(ckey, opened, Empty::Omit);
        }
    }
    w.close_map(key, opened, Empty::Omit);
}

// ─── Legend ────────────────────────────────────────────────────────

/// A `LegendTheme`'s entries (shared by the theme's legend and the
/// named variants). `spacing` / `gap` belong to the plot sub-theme
/// and emit only for the theme's own legend.
fn emit_legend_fields(w: &mut Writer, legend: &LegendTheme, base: &LegendTheme, full: bool) {
    emit_slot(
        w,
        "background",
        &legend.background,
        &base.background,
        full,
        emit_rect_element,
    );
    emit_slot(
        w,
        "title",
        &legend.title,
        &base.title,
        full,
        emit_text_element,
    );
    if full || legend.margin != base.margin {
        w.scalar("margin", &fmt_margin(legend.margin));
    }
    if full || legend.padding != base.padding {
        w.scalar("padding", &fmt_margin(legend.padding));
    }
    if full || legend.direction != base.direction {
        w.scalar(
            "direction",
            match legend.direction {
                crate::plot::theme::Direction::Auto => "auto",
                crate::plot::theme::Direction::Horizontal => "horizontal",
                crate::plot::theme::Direction::Vertical => "vertical",
            },
        );
    }
    if full || legend.axis != base.axis {
        let opened = w.open_map("axis");
        emit_axis_theme(w, &legend.axis, &base.axis, full);
        w.close_map("axis", opened, Empty::Emit);
    }
    if full || legend.key != base.key {
        let opened = w.open_map("key");
        emit_slot(
            w,
            "frame",
            &legend.key.frame,
            &base.key.frame,
            full,
            emit_rect_element,
        );
        if full || legend.key.width != base.key.width {
            w.scalar("width", &opt_length(&legend.key.width));
        }
        if full || legend.key.height != base.key.height {
            w.scalar("height", &opt_length(&legend.key.height));
        }
        if full || legend.key.spacing != base.key.spacing {
            w.scalar("spacing", &fmt_length(legend.key.spacing));
        }
        w.close_map("key", opened, Empty::Emit);
    }
    if full || legend.bar != base.bar {
        let opened = w.open_map("bar");
        if full || legend.bar.length != base.bar.length {
            w.scalar("length", &opt_length(&legend.bar.length));
        }
        if full || legend.bar.width != base.bar.width {
            w.scalar("width", &opt_length(&legend.bar.width));
        }
        emit_slot(
            w,
            "frame",
            &legend.bar.frame,
            &base.bar.frame,
            full,
            emit_rect_element,
        );
        w.close_map("bar", opened, Empty::Emit);
    }
}

// ─── Geom defaults ─────────────────────────────────────────────────

/// A tri-state geom color: `none` for the terminal no-color, the
/// color expression otherwise.
fn geom_color(color: &Option<ThemeColor>) -> String {
    match color {
        Some(c) => color_str(c),
        None => "none".to_string(),
    }
}

/// An optional pt scalar: the value with its unit, or `null` —
/// clear back to the draw-time format constant — when unset.
fn opt_pt(v: &Option<f64>) -> String {
    match v {
        Some(v) => format!("{}pt", fmt_num(*v)),
        None => "null".to_string(),
    }
}

/// An optional unitless-number scalar, same convention as [`opt_pt`].
fn opt_num(v: &Option<f64>) -> String {
    match v {
        Some(v) => fmt_num(*v),
        None => "null".to_string(),
    }
}

/// An optional length scalar, same convention as [`opt_pt`].
fn opt_length(v: &Option<Length>) -> String {
    match v {
        Some(v) => fmt_length(*v),
        None => "null".to_string(),
    }
}

/// An optional font-weight scalar, same convention as [`opt_pt`].
fn opt_weight(v: &Option<u16>) -> String {
    match v {
        Some(v) => weight_str(*v),
        None => "null".to_string(),
    }
}

/// The `plot.geom` map: every geom's concrete defaults, per field in
/// diff mode.
fn emit_geom(w: &mut Writer, geom: &GeomTheme, base: &GeomTheme, full: bool) {
    let opened = w.open_map("geom");
    {
        let d = &geom.point;
        if full || d != &base.point {
            let opened = w.open_map("point");
            if full || d.size_pt != base.point.size_pt {
                w.scalar("size", &opt_pt(&d.size_pt));
            }
            if full || d.shape != base.point.shape {
                w.scalar(
                    "shape",
                    &d.shape
                        .as_deref()
                        .map(yaml_str)
                        .unwrap_or_else(|| "null".to_string()),
                );
            }
            if full || d.fill != base.point.fill {
                w.scalar("fill", &geom_color(&d.fill));
            }
            if full || d.stroke != base.point.stroke {
                w.scalar("stroke", &geom_color(&d.stroke));
            }
            if full || d.stroke_width_pt != base.point.stroke_width_pt {
                w.scalar("stroke_width", &opt_pt(&d.stroke_width_pt));
            }
            w.close_map("point", opened, Empty::Emit);
        }
    }
    for (key, d, b) in [
        ("line", &geom.line, &base.line),
        ("segment", &geom.segment, &base.segment),
        ("bspline", &geom.bspline, &base.bspline),
    ] {
        if full || d != b {
            let opened = w.open_map(key);
            emit_line_defaults(w, d, b, full);
            w.close_map(key, opened, Empty::Emit);
        }
    }
    for (key, d, b) in [
        ("polygon", &geom.polygon, &base.polygon),
        ("rect", &geom.rect, &base.rect),
        ("ellipse", &geom.ellipse, &base.ellipse),
        ("wedge", &geom.wedge, &base.wedge),
        ("ribbon", &geom.ribbon, &base.ribbon),
        ("ribbon_bspline", &geom.ribbon_bspline, &base.ribbon_bspline),
    ] {
        if full || d != b {
            let opened = w.open_map(key);
            emit_shape_defaults(w, d, b, full);
            w.close_map(key, opened, Empty::Emit);
        }
    }
    {
        let (d, b) = (&geom.text, &base.text);
        if full || d != b {
            let opened = w.open_map("text");
            if full || d.size_pt != b.size_pt {
                w.scalar("size", &opt_pt(&d.size_pt));
            }
            if full || d.anchor_x != b.anchor_x {
                w.scalar("anchor_x", &opt_num(&d.anchor_x));
            }
            if full || d.anchor_y != b.anchor_y {
                w.scalar("anchor_y", &opt_num(&d.anchor_y));
            }
            emit_text_geom_fields(
                w,
                &TextGeomFieldsRef::from_text(d),
                &TextGeomFieldsRef::from_text(b),
                full,
            );
            w.close_map("text", opened, Empty::Emit);
        }
    }
    {
        let (d, b) = (&geom.text_path, &base.text_path);
        if full || d != b {
            let opened = w.open_map("text_path");
            if full || d.size_pt != b.size_pt {
                w.scalar("size", &opt_pt(&d.size_pt));
            }
            if full || d.anchor_x != b.anchor_x {
                w.scalar("anchor_x", &opt_num(&d.anchor_x));
            }
            if full || d.anchor_y != b.anchor_y {
                w.scalar("anchor_y", &opt_num(&d.anchor_y));
            }
            emit_text_geom_fields(
                w,
                &TextGeomFieldsRef::from_path(d),
                &TextGeomFieldsRef::from_path(b),
                full,
            );
            w.close_map("text_path", opened, Empty::Emit);
        }
    }
    {
        let d = &geom.text_fit;
        if full || d != &base.text_fit {
            let opened = w.open_map("text_fit");
            if full || d.min_font_pt != base.text_fit.min_font_pt {
                w.scalar("min_font", &opt_pt(&d.min_font_pt));
            }
            if full || d.max_font_pt != base.text_fit.max_font_pt {
                w.scalar("max_font", &opt_pt(&d.max_font_pt));
            }
            emit_text_geom_fields(
                w,
                &TextGeomFieldsRef::from_fit(d),
                &TextGeomFieldsRef::from_fit(&base.text_fit),
                full,
            );
            w.close_map("text_fit", opened, Empty::Emit);
        }
    }
    {
        let d: &ImageDefaults = &geom.image;
        if full || d != &base.image {
            let opened = w.open_map("image");
            if full || d.anchor_x != base.image.anchor_x {
                w.scalar("anchor_x", &opt_num(&d.anchor_x));
            }
            if full || d.anchor_y != base.image.anchor_y {
                w.scalar("anchor_y", &opt_num(&d.anchor_y));
            }
            if full || d.fit != base.image.fit {
                w.scalar("fit", fit_name(d.fit));
            }
            if full || d.sampling != base.image.sampling {
                w.scalar("sampling", sampling_name(d.sampling));
            }
            if full || d.opacity != base.image.opacity {
                w.scalar("opacity", &opt_num(&d.opacity));
            }
            w.close_map("image", opened, Empty::Emit);
        }
    }
    if full || geom.marker_outline_pt != base.marker_outline_pt {
        w.scalar("marker_outline", &opt_pt(&geom.marker_outline_pt));
    }
    w.close_map("geom", opened, Empty::Omit);
}

/// Stroke-only geom defaults (`line`, `segment`, `bspline`).
fn emit_line_defaults(w: &mut Writer, d: &LineDefaults, b: &LineDefaults, full: bool) {
    if full || d.stroke != b.stroke {
        w.scalar("stroke", &geom_color(&d.stroke));
    }
    if full || d.linewidth_pt != b.linewidth_pt {
        w.scalar("width", &opt_pt(&d.linewidth_pt));
    }
    if full || d.cap != b.cap {
        w.scalar("cap", cap_name(d.cap));
    }
    if full || d.join != b.join {
        w.scalar("join", join_name(d.join));
    }
}

/// Fill + stroke geom defaults (`polygon`, `rect`, `ellipse`,
/// `wedge`, `ribbon`, `ribbon_bspline`).
fn emit_shape_defaults(w: &mut Writer, d: &ShapeDefaults, b: &ShapeDefaults, full: bool) {
    if full || d.fill != b.fill {
        w.scalar("fill", &geom_color(&d.fill));
    }
    if full || d.stroke != b.stroke {
        w.scalar("stroke", &geom_color(&d.stroke));
    }
    if full || d.linewidth_pt != b.linewidth_pt {
        w.scalar("width", &opt_pt(&d.linewidth_pt));
    }
    if full || d.cap != b.cap {
        w.scalar("cap", cap_name(d.cap));
    }
    if full || d.join != b.join {
        w.scalar("join", join_name(d.join));
    }
}

/// Read-only views onto the fields `TextDefaults` /
/// `TextPathDefaults` / `TextFitDefaults` share, so one emitter
/// covers all three. The `bg_*` fields are views only where the type
/// carries them — `None` for `TextPathDefaults`, which has no label
/// background.
struct TextGeomFieldsRef<'a> {
    weight: &'a Option<u16>,
    fill: &'a Option<ThemeColor>,
    bg_fill: Option<&'a Option<ThemeColor>>,
    bg_stroke: Option<&'a Option<ThemeColor>>,
    bg_linewidth_pt: Option<&'a Option<f64>>,
    tracking: &'a f64,
    underline: &'a bool,
    strikethrough: &'a bool,
    text_stroke: &'a Option<ThemeColor>,
    text_linewidth_pt: &'a Option<f64>,
    markdown: &'a bool,
}

impl<'a> TextGeomFieldsRef<'a> {
    fn from_text(d: &'a TextDefaults) -> Self {
        Self {
            weight: &d.weight,
            fill: &d.fill,
            bg_fill: Some(&d.bg_fill),
            bg_stroke: Some(&d.bg_stroke),
            bg_linewidth_pt: Some(&d.bg_linewidth_pt),
            tracking: &d.tracking,
            underline: &d.underline,
            strikethrough: &d.strikethrough,
            text_stroke: &d.text_stroke,
            text_linewidth_pt: &d.text_linewidth_pt,
            markdown: &d.markdown,
        }
    }

    fn from_path(d: &'a crate::plot::theme::TextPathDefaults) -> Self {
        Self {
            weight: &d.weight,
            fill: &d.fill,
            bg_fill: None,
            bg_stroke: None,
            bg_linewidth_pt: None,
            tracking: &d.tracking,
            underline: &d.underline,
            strikethrough: &d.strikethrough,
            text_stroke: &d.text_stroke,
            text_linewidth_pt: &d.text_linewidth_pt,
            markdown: &d.markdown,
        }
    }

    fn from_fit(d: &'a TextFitDefaults) -> Self {
        Self {
            weight: &d.weight,
            fill: &d.fill,
            bg_fill: Some(&d.bg_fill),
            bg_stroke: Some(&d.bg_stroke),
            bg_linewidth_pt: Some(&d.bg_linewidth_pt),
            tracking: &d.tracking,
            underline: &d.underline,
            strikethrough: &d.strikethrough,
            text_stroke: &d.text_stroke,
            text_linewidth_pt: &d.text_linewidth_pt,
            markdown: &d.markdown,
        }
    }
}

/// The fields `TextDefaults` and `TextFitDefaults` share.
fn emit_text_geom_fields(w: &mut Writer, d: &TextGeomFieldsRef, b: &TextGeomFieldsRef, full: bool) {
    if full || d.weight != b.weight {
        w.scalar("weight", &opt_weight(d.weight));
    }
    if full || d.fill != b.fill {
        w.scalar("fill", &geom_color(d.fill));
    }
    if let (Some(d_bg), Some(b_bg)) = (d.bg_fill, b.bg_fill) {
        if full || d_bg != b_bg {
            w.scalar("bg_fill", &geom_color(d_bg));
        }
    }
    if let (Some(d_bg), Some(b_bg)) = (d.bg_stroke, b.bg_stroke) {
        if full || d_bg != b_bg {
            w.scalar("bg_stroke", &geom_color(d_bg));
        }
    }
    if let (Some(d_bg), Some(b_bg)) = (d.bg_linewidth_pt, b.bg_linewidth_pt) {
        if full || d_bg != b_bg {
            w.scalar("bg_linewidth", &opt_pt(d_bg));
        }
    }
    if full || d.tracking != b.tracking {
        w.scalar("tracking", &fmt_num(*d.tracking));
    }
    if full || d.underline != b.underline {
        w.scalar("underline", &d.underline.to_string());
    }
    if full || d.strikethrough != b.strikethrough {
        w.scalar("strikethrough", &d.strikethrough.to_string());
    }
    if full || d.text_stroke != b.text_stroke {
        w.scalar("text_stroke", &geom_color(d.text_stroke));
    }
    if full || d.text_linewidth_pt != b.text_linewidth_pt {
        w.scalar("text_linewidth", &opt_pt(d.text_linewidth_pt));
    }
    if full || d.markdown != b.markdown {
        w.scalar("markdown", &d.markdown.to_string());
    }
}

// ─── Table ─────────────────────────────────────────────────────────

/// A `TableCellTheme`'s entries: text / background slots and the
/// sparse padding.
fn emit_cell_theme(w: &mut Writer, cell: &TableCellTheme, base: &TableCellTheme, full: bool) {
    emit_slot(w, "text", &cell.text, &base.text, full, emit_text_element);
    emit_slot(
        w,
        "background",
        &cell.background,
        &base.background,
        full,
        emit_rect_element,
    );
    match emit_field(&cell.padding, &base.padding, full) {
        Emit::Set => {
            let part = cell.padding.as_ref().unwrap();
            let empty = MarginPart::default();
            let base_part = base.padding.as_ref().unwrap_or(&empty);
            if let Some(diff) = margin_part_diff(part, base_part, full) {
                w.scalar("padding", &fmt_margin_part(diff));
            }
        }
        Emit::Reset => w.scalar("padding", "null"),
        Emit::Skip => {}
    }
}

/// A cell layer that emits even when empty (`heading.stub_head` and
/// friends load as the empty map).
fn emit_cell_layer(
    w: &mut Writer,
    key: &str,
    cell: &TableCellTheme,
    base: &TableCellTheme,
    full: bool,
) {
    if !full && cell == base {
        return;
    }
    let opened = w.open_map(key);
    emit_cell_theme(w, cell, base, full);
    w.close_map(key, opened, Empty::Emit);
}

/// The `table.rules` map, one `RegionRules` per region.
fn emit_rules(w: &mut Writer, rules: &TableRules, base: &TableRules, full: bool) {
    let regions: [(&str, &RegionRules, &RegionRules); 9] = [
        ("all", &rules.all, &base.all),
        ("header", &rules.header, &base.header),
        ("labels", &rules.labels, &base.labels),
        ("stub", &rules.stub, &base.stub),
        ("body", &rules.body, &base.body),
        ("summary", &rules.summary, &base.summary),
        ("grand_summary", &rules.grand_summary, &base.grand_summary),
        ("footer", &rules.footer, &base.footer),
        ("row_group", &rules.row_group, &base.row_group),
    ];
    for (key, region, b) in regions {
        if !full && region == b {
            continue;
        }
        let opened = w.open_map(key);
        emit_slot(
            w,
            "horizontal",
            &region.horizontal,
            &b.horizontal,
            full,
            emit_line_element,
        );
        emit_slot(
            w,
            "vertical",
            &region.vertical,
            &b.vertical,
            full,
            emit_line_element,
        );
        emit_slot(w, "frame", &region.frame, &b.frame, full, emit_rect_element);
        w.close_map(key, opened, Empty::Emit);
    }
}

/// The `table` section.
fn emit_table(w: &mut Writer, table: &TableTheme, base: &TableTheme, full: bool) {
    let opened = w.open_map("table");
    for (key, slot, b) in [
        ("title", &table.title, &base.title),
        ("subtitle", &table.subtitle, &base.subtitle),
        ("caption", &table.caption, &base.caption),
        ("footnote", &table.footnote, &base.footnote),
    ] {
        emit_slot(w, key, slot, b, full, emit_text_element);
    }
    if full || table.heading != base.heading {
        let opened = w.open_map("heading");
        let h: &TableHeading = &table.heading;
        emit_cell_layer(w, "all", &h.all, &base.heading.all, full);
        emit_cell_layer(w, "spanner", &h.spanner, &base.heading.spanner, full);
        emit_cell_layer(
            w,
            "column_label",
            &h.column_label,
            &base.heading.column_label,
            full,
        );
        emit_cell_layer(w, "stub_head", &h.stub_head, &base.heading.stub_head, full);
        w.close_map("heading", opened, Empty::Emit);
    }
    for (key, a, b) in [
        ("body", &table.body, &base.body),
        ("columns", &table.columns, &base.columns),
    ] {
        if !full && a == b {
            continue;
        }
        let opened = w.open_map(key);
        let a: &Alternating<TableCellTheme> = a;
        emit_cell_layer(w, "all", &a.all, &b.all, full);
        emit_cell_layer(w, "odd", &a.odd, &b.odd, full);
        emit_cell_layer(w, "even", &a.even, &b.even, full);
        w.close_map(key, opened, Empty::Emit);
    }
    emit_cell_layer(w, "stub", &table.stub, &base.stub, full);
    emit_cell_layer(w, "row_group", &table.row_group, &base.row_group, full);
    emit_cell_layer(w, "summary", &table.summary, &base.summary, full);
    emit_cell_layer(
        w,
        "grand_summary",
        &table.grand_summary,
        &base.grand_summary,
        full,
    );
    if full || table.rules != base.rules {
        let opened = w.open_map("rules");
        emit_rules(w, &table.rules, &base.rules, full);
        w.close_map("rules", opened, Empty::Emit);
    }
    for (key, curr, b) in [
        ("cell_padding", &table.cell_padding, &base.cell_padding),
        ("title_padding", &table.title_padding, &base.title_padding),
        (
            "subtitle_padding",
            &table.subtitle_padding,
            &base.subtitle_padding,
        ),
        (
            "caption_padding",
            &table.caption_padding,
            &base.caption_padding,
        ),
        (
            "footnote_padding",
            &table.footnote_padding,
            &base.footnote_padding,
        ),
    ] {
        if full {
            w.scalar(key, &fmt_margin(*curr));
        } else {
            let curr_part = MarginPart::from(*curr);
            let base_part = MarginPart::from(*b);
            if let Some(diff) = margin_part_diff(&curr_part, &base_part, full) {
                w.scalar(key, &fmt_margin_part(diff));
            }
        }
    }
    if full || table.halign != base.halign {
        w.scalar("halign", halign_name(table.halign));
    }
    if full || table.valign != base.valign {
        w.scalar("valign", valign_name(table.valign));
    }
    if full || table.spanner_gap != base.spanner_gap {
        w.scalar("spanner_gap", &fmt_length(table.spanner_gap));
    }
    w.close_map("table", opened, Empty::Omit);
}

// ─── Rich text ─────────────────────────────────────────────────────

/// The `rich_text` section. A full export always spells the sheet as
/// `base: default` plus overlays (the null theme it seals against
/// carries an *empty* sheet, so omission would load one). A diff is
/// omitted when the sheet is the base's own, and otherwise emits
/// `base: inherit` — the overlay lands on the extended theme's own
/// sheet at load — plus the changed entries and `none` for removals,
/// when every changed entry overlays cleanly, and falls back to
/// `base: empty` plus the whole sheet when one doesn't (a field the
/// base sets has no removal spelling within an entry).
fn emit_rich_text(w: &mut Writer, theme: &Theme, base: &Theme, full: bool) {
    let sheet: &RichTextStyleSheet = &theme.rich_text;
    let entries: std::collections::BTreeMap<String, StyleDelta> = sheet
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect();
    let (base_word, base_entries, removed): (
        &str,
        Option<std::collections::BTreeMap<String, StyleDelta>>,
        Vec<String>,
    ) = if full {
        // A full export seals over the null theme's *empty* sheet, so
        // the document must say what the sheet builds on: the default
        // sheet, with the theme's own entries as an overlay and
        // `none` for selectors the theme dropped.
        let default_entries: std::collections::BTreeMap<String, StyleDelta> =
            RichTextStyleSheet::new()
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect();
        let removed: Vec<String> = default_entries
            .keys()
            .filter(|k| !entries.contains_key(*k))
            .cloned()
            .collect();
        ("default", Some(default_entries), removed)
    } else {
        if base.rich_text == theme.rich_text {
            return;
        }
        let bases: std::collections::BTreeMap<String, StyleDelta> = base
            .rich_text
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect();
        // Every changed or added entry must be expressible as an
        // overlay over the base's: `base.overlay(target) == target`.
        let expressible = entries
            .iter()
            .all(|(name, delta)| bases.get(name).is_none_or(|b| b.overlay(delta) == *delta));
        if !expressible {
            // A field the base sets has no removal spelling within an
            // entry — spell the whole sheet over an empty base.
            ("empty", None, Vec::new())
        } else {
            let removed: Vec<String> = bases
                .keys()
                .filter(|k| !entries.contains_key(*k))
                .cloned()
                .collect();
            // An expressible diff overlays the extended theme's sheet
            // in place.
            ("inherit", Some(bases), removed)
        }
    };
    let opened = w.open_map("rich_text");
    w.scalar("base", base_word);
    let opened_sel = w.open_map("selectors");
    for name in &removed {
        w.scalar(&yaml_str(name), "none");
    }
    for (name, delta) in &entries {
        let base_delta = base_entries.as_ref().and_then(|b| b.get(name));
        if base_delta == Some(delta) {
            continue;
        }
        let empty = StyleDelta::empty();
        let base_or_empty = base_delta.unwrap_or(&empty);
        let opened_entry = w.open_map(&yaml_str(name));
        emit_style_delta(w, delta, base_or_empty, base_delta.is_none());
        w.close_map(&yaml_str(name), opened_entry, Empty::Emit);
    }
    w.close_map("selectors", opened_sel, Empty::Emit);
    w.close_map("rich_text", opened, Empty::Omit);
}

/// A part's `rich_text` section, serialized from the part itself so
/// the base choice survives: `inherit` stays `inherit` (omitted, the
/// loader's default) rather than materializing over a sheet the part
/// will never see.
fn emit_rich_text_part(w: &mut Writer, part: &crate::text::rich::RichTextSheetPart) {
    use crate::text::rich::RichTextSheetBase;
    let opened = w.open_map("rich_text");
    match part.base {
        RichTextSheetBase::Inherit => {}
        RichTextSheetBase::Default => w.scalar("base", "default"),
        RichTextSheetBase::Empty => w.scalar("base", "empty"),
    }
    let mut entries: Vec<(&String, &Option<StyleDelta>)> = part.entries.iter().collect();
    entries.sort_by(|a, b| a.0.cmp(b.0));
    let opened_sel = w.open_map("selectors");
    for (name, delta) in entries {
        match delta {
            None => w.scalar(&yaml_str(name), "none"),
            Some(d) => {
                let opened_entry = w.open_map(&yaml_str(name));
                emit_style_delta(w, d, &StyleDelta::empty(), true);
                w.close_map(&yaml_str(name), opened_entry, Empty::Emit);
            }
        }
    }
    w.close_map("selectors", opened_sel, Empty::Omit);
    w.close_map("rich_text", opened, Empty::Emit);
}

/// A `StyleDelta`'s entries, in the parser's key order.
fn emit_style_delta(w: &mut Writer, delta: &StyleDelta, base: &StyleDelta, full: bool) {
    if field(&delta.family, &base.family, full) {
        w.scalar("family", &yaml_str(delta.family.as_ref().unwrap()));
    }
    if field(&delta.weight, &base.weight, full) {
        w.scalar("weight", &weight_str(delta.weight.unwrap()));
    }
    if field(&delta.italic, &base.italic, full) {
        w.scalar("italic", &delta.italic.unwrap().to_string());
    }
    if field(&delta.width, &base.width, full) {
        w.scalar("width", &fmt_num32(delta.width.unwrap()));
    }
    if field(&delta.size, &base.size, full) {
        w.scalar("size", &fmt_length_spec(delta.size.unwrap()));
    }
    if field(&delta.color, &base.color, full) {
        w.scalar("color", &color_str(delta.color.as_ref().unwrap()));
    }
    if field(&delta.tracking, &base.tracking, full) {
        w.scalar("tracking", &fmt_num32(delta.tracking.unwrap()));
    }
    if field(&delta.underline, &base.underline, full) {
        w.scalar("underline", &delta.underline.unwrap().to_string());
    }
    if field(&delta.strikethrough, &base.strikethrough, full) {
        w.scalar("strikethrough", &delta.strikethrough.unwrap().to_string());
    }
    if field(&delta.baseline, &base.baseline, full) {
        w.scalar("baseline", &fmt_length_spec(delta.baseline.unwrap()));
    }
    if field(&delta.text_stroke, &base.text_stroke, full) {
        w.scalar(
            "text_stroke",
            &color_str(delta.text_stroke.as_ref().unwrap()),
        );
    }
    if field(&delta.text_stroke_width, &base.text_stroke_width, full) {
        w.scalar(
            "text_stroke_width",
            &fmt_length_spec(delta.text_stroke_width.unwrap()),
        );
    }
    if field(&delta.features, &base.features, full) {
        let features = delta.features.as_ref().unwrap();
        let parts: Vec<String> = features
            .iter()
            .map(|f| {
                let tag = String::from_utf8_lossy(&f.tag);
                let value = match f.value {
                    0 => "false".to_string(),
                    1 => "true".to_string(),
                    n => n.to_string(),
                };
                format!("{tag}: {value}")
            })
            .collect();
        w.scalar("features", &format!("{{ {} }}", parts.join(", ")));
    }
    if field(&delta.lineheight, &base.lineheight, full) {
        w.scalar(
            "lineheight",
            &fmt_lineheight_spec(delta.lineheight.unwrap()),
        );
    }
    if field(&delta.align, &base.align, full) {
        w.scalar("align", halign_name(delta.align.unwrap()));
    }
    if field(&delta.text_direction, &base.text_direction, full) {
        w.scalar(
            "text_direction",
            match delta.text_direction.unwrap() {
                RichDirection::Auto => "auto",
                RichDirection::Ltr => "ltr",
                RichDirection::Rtl => "rtl",
            },
        );
    }
    if field(&delta.indent, &base.indent, full) {
        w.scalar("indent", &fmt_length_spec(delta.indent.unwrap()));
    }
    if field(&delta.hanging, &base.hanging, full) {
        w.scalar("hanging", &fmt_length_spec(delta.hanging.unwrap()));
    }
    if field(&delta.margin, &base.margin, full) {
        w.scalar("margin", &fmt_rich_margin(delta.margin.unwrap()));
    }
    if field(&delta.padding, &base.padding, full) {
        w.scalar("padding", &fmt_rich_margin(delta.padding.unwrap()));
    }
    if field(&delta.background, &base.background, full) {
        w.scalar("background", &color_str(delta.background.as_ref().unwrap()));
    }
    if field(&delta.border_color, &base.border_color, full) {
        w.scalar(
            "border_color",
            &color_str(delta.border_color.as_ref().unwrap()),
        );
    }
    if field(&delta.border_width, &base.border_width, full) {
        w.scalar(
            "border_width",
            &fmt_rich_margin(delta.border_width.unwrap()),
        );
    }
    if field(&delta.border_radius, &base.border_radius, full) {
        w.scalar(
            "border_radius",
            &fmt_length_spec(delta.border_radius.unwrap()),
        );
    }
    if field(&delta.border_type, &base.border_type, full) {
        emit_linetype(w, "border_type", delta.border_type.as_ref().unwrap());
    }
    if field(&delta.bullet, &base.bullet, full) {
        let parts: Vec<String> = delta
            .bullet
            .as_ref()
            .unwrap()
            .iter()
            .map(|b| yaml_str(b))
            .collect();
        w.scalar("bullet", &format!("[{}]", parts.join(", ")));
    }
    if (full || delta.skip_inherit != base.skip_inherit) && !delta.skip_inherit.is_empty() {
        let fields: [(&str, StyleField); 23] = [
            ("family", StyleField::Family),
            ("weight", StyleField::Weight),
            ("italic", StyleField::Italic),
            ("width", StyleField::Width),
            ("size", StyleField::Size),
            ("color", StyleField::Color),
            ("tracking", StyleField::Tracking),
            ("underline", StyleField::Underline),
            ("strikethrough", StyleField::Strikethrough),
            ("baseline", StyleField::Baseline),
            ("text_stroke", StyleField::TextStroke),
            ("text_stroke_width", StyleField::TextStrokeWidth),
            ("lineheight", StyleField::LineHeight),
            ("align", StyleField::Align),
            ("indent", StyleField::Indent),
            ("hanging", StyleField::Hanging),
            ("margin", StyleField::Margin),
            ("padding", StyleField::Padding),
            ("background", StyleField::Background),
            ("border_color", StyleField::BorderColor),
            ("border_width", StyleField::BorderWidth),
            ("border_radius", StyleField::BorderRadius),
            ("bullet", StyleField::Bullet),
        ];
        let names: Vec<&str> = fields
            .iter()
            .filter(|(_, v)| delta.skip_inherit.contains(*v))
            .map(|(n, _)| *n)
            .collect();
        w.scalar("skip_inherit", &format!("[{}]", names.join(", ")));
    }
}

// ─── Palette and root ──────────────────────────────────────────────

/// The `palette` block: anchors plus the named map. A diff emits the
/// differing entries and spells removals as `none`.
fn emit_palette(w: &mut Writer, palette: &Palette, base: &Palette, full: bool) {
    let opened = w.open_map("palette");
    if full || palette.paper != base.paper {
        w.scalar("paper", &format!("\"{}\"", fmt_hex(&palette.paper)));
    }
    if full || palette.ink != base.ink {
        w.scalar("ink", &format!("\"{}\"", fmt_hex(&palette.ink)));
    }
    if full || palette.accent != base.accent {
        w.scalar("accent", &format!("\"{}\"", fmt_hex(&palette.accent)));
    }
    let named_opened = w.open_map("named");
    for (name, def) in &palette.named {
        if !full && base.named.get(name) == Some(def) {
            continue;
        }
        w.scalar(&yaml_str(name), &color_str(def));
    }
    if !full {
        for name in base.named.keys() {
            if !palette.named.contains_key(name) {
                w.scalar(&yaml_str(name), "none");
            }
        }
    }
    w.close_map("named", named_opened, Empty::Omit);
    w.close_map("palette", opened, Empty::Omit);
}

/// The whole theme. `base` is the theme the loader merges the
/// document over (`Theme::default()` for a full export); `full`
/// selects spelling everything out over emitting only the diff.
fn emit_theme(w: &mut Writer, theme: &Theme, base: &Theme, full: bool) {
    emit_theme_with(w, theme, base, full, true, true, None);
}

/// [`emit_theme`], with the palette and root margin / padding
/// sections optional — a part export emits those from the part
/// itself, where explicit removals and zeroed sides survive — and
/// `rich_part` overriding the rich-text section with the part's own
/// base choice, for the same reason.
#[allow(clippy::too_many_arguments)]
fn emit_theme_with(
    w: &mut Writer,
    theme: &Theme,
    base: &Theme,
    full: bool,
    with_palette: bool,
    with_root_margins: bool,
    rich_part: Option<&crate::text::rich::RichTextSheetPart>,
) {
    // A diff's `extends` line is already out, so its first section
    // separates from it; a full export starts at the top of the file.
    let mut first = full;
    if with_palette {
        w.section(&mut first, |w| {
            emit_palette(w, &theme.palette, &base.palette, full)
        });
    }
    w.section(&mut first, |w| {
        if full || theme.text != base.text {
            let opened = w.open_map("text");
            emit_text_element(w, &theme.text, &base.text, full);
            w.close_map("text", opened, Empty::Emit);
        }
        if full || theme.line != base.line {
            let opened = w.open_map("line");
            emit_line_element(w, &theme.line, &base.line, full);
            w.close_map("line", opened, Empty::Emit);
        }
        if full || theme.rect != base.rect {
            let opened = w.open_map("rect");
            emit_rect_element(w, &theme.rect, &base.rect, full);
            w.close_map("rect", opened, Empty::Emit);
        }
    });
    w.section(&mut first, |w| {
        emit_slot(
            w,
            "title",
            &theme.title,
            &base.title,
            full,
            emit_text_element,
        );
        emit_slot(
            w,
            "subtitle",
            &theme.subtitle,
            &base.subtitle,
            full,
            emit_text_element,
        );
        emit_slot(
            w,
            "caption",
            &theme.caption,
            &base.caption,
            full,
            emit_text_element,
        );
        if full || theme.text_align_to != base.text_align_to {
            w.scalar("text_align_to", align_to_name(theme.text_align_to));
        }
        emit_slot(
            w,
            "background",
            &theme.background,
            &base.background,
            full,
            emit_rect_element,
        );
        if full {
            w.scalar("margin", &fmt_margin(theme.margin));
            w.scalar("padding", &fmt_margin(theme.padding));
        } else if !with_root_margins {
            // Emitted from the part itself.
        } else {
            let margin = MarginPart::from(theme.margin);
            let padding = MarginPart::from(theme.padding);
            if let Some(diff) = margin_part_diff(&margin, &MarginPart::from(base.margin), full) {
                w.scalar("margin", &fmt_margin_part(diff));
            }
            if let Some(diff) = margin_part_diff(&padding, &MarginPart::from(base.padding), full) {
                w.scalar("padding", &fmt_margin_part(diff));
            }
        }
        let locale_differs = if full {
            theme.locale != crate::scales::Locale::default()
        } else {
            theme.locale != base.locale
        };
        if locale_differs {
            w.scalar("locale", &yaml_str(theme.locale.tag()));
        }
    });
    w.section(&mut first, |w| match rich_part {
        Some(part) => emit_rich_text_part(w, part),
        None => emit_rich_text(w, theme, base, full),
    });
    w.section(&mut first, |w| {
        if full || theme.plot != base.plot {
            let opened = w.open_map("plot");
            emit_plot(w, theme, base, full);
            w.close_map("plot", opened, Empty::Omit);
        }
    });
    w.section(&mut first, |w| {
        emit_table(w, &theme.table, &base.table, full)
    });
}

/// The `plot` section: panel chrome, axes, legends, strips and geom
/// defaults.
fn emit_plot(w: &mut Writer, theme: &Theme, base: &Theme, full: bool) {
    let plot = &theme.plot;
    let b = &base.plot;
    {
        let panel_differs = full
            || plot.panel_background != b.panel_background
            || plot.panel_border != b.panel_border
            || plot.panel_grid_major != b.panel_grid_major
            || plot.panel_grid_minor != b.panel_grid_minor;
        if panel_differs {
            let opened = w.open_map("panel");
            emit_slot(
                w,
                "background",
                &plot.panel_background,
                &b.panel_background,
                full,
                emit_rect_element,
            );
            emit_slot(
                w,
                "border",
                &plot.panel_border,
                &b.panel_border,
                full,
                emit_rect_element,
            );
            if full
                || plot.panel_grid_major != b.panel_grid_major
                || plot.panel_grid_minor != b.panel_grid_minor
            {
                let opened = w.open_map("grid");
                emit_per_channel(
                    w,
                    "major",
                    &plot.panel_grid_major,
                    &b.panel_grid_major,
                    full,
                );
                emit_per_channel(
                    w,
                    "minor",
                    &plot.panel_grid_minor,
                    &b.panel_grid_minor,
                    full,
                );
                w.close_map("grid", opened, Empty::Omit);
            }
            w.close_map("panel", opened, Empty::Omit);
        }
    }
    if full || plot.axis != b.axis {
        emit_per_axis(w, &plot.axis, &b.axis, full);
    }
    {
        let legend_differs = full
            || plot.legend != b.legend
            || plot.legend_spacing != b.legend_spacing
            || plot.legend_gap != b.legend_gap;
        if legend_differs {
            let opened = w.open_map("legend");
            emit_legend_fields(w, &plot.legend, &b.legend, full);
            if full || plot.legend_spacing != b.legend_spacing {
                w.scalar("spacing", &fmt_length(plot.legend_spacing));
            }
            if full || plot.legend_gap != b.legend_gap {
                w.scalar("gap", &fmt_length(plot.legend_gap));
            }
            w.close_map("legend", opened, Empty::Emit);
        }
    }
    {
        // A diff also spells removals: a variant the base holds and
        // the theme does not exports as `name: none`.
        let removals: Vec<&String> = if full {
            Vec::new()
        } else {
            b.legend_variants
                .keys()
                .filter(|k| !plot.legend_variants.contains_key(*k))
                .collect()
        };
        if (full || plot.legend_variants != b.legend_variants)
            && !(plot.legend_variants.is_empty() && removals.is_empty())
        {
            let opened = w.open_map("legend_variants");
            let mut names: Vec<&String> = plot
                .legend_variants
                .keys()
                .chain(removals.iter().copied())
                .collect();
            names.sort();
            for name in names {
                let Some(variant) = plot.legend_variants.get(name) else {
                    w.scalar(&yaml_str(name), "none");
                    continue;
                };
                let base_variant = b.legend_variants.get(name);
                if !full && base_variant == Some(variant) {
                    continue;
                }
                let empty;
                let base_or_empty = match base_variant {
                    Some(v) if !full => v,
                    _ => {
                        empty = LegendTheme::default();
                        &empty
                    }
                };
                let opened = w.open_map(&yaml_str(name));
                emit_legend_fields(w, variant, base_or_empty, full || base_variant.is_none());
                w.close_map(&yaml_str(name), opened, Empty::Emit);
            }
            w.close_map("legend_variants", opened, Empty::Omit);
        }
    }
    {
        let strip_differs = full
            || plot.strip_background != b.strip_background
            || plot.strip_text != b.strip_text
            || plot.strip_padding != b.strip_padding;
        if strip_differs {
            let opened = w.open_map("strip");
            emit_sided(
                w,
                "background",
                &plot.strip_background,
                &b.strip_background,
                full,
                emit_rect_element,
            );
            emit_sided(
                w,
                "text",
                &plot.strip_text,
                &b.strip_text,
                full,
                emit_text_element,
            );
            if full {
                w.scalar("padding", &fmt_margin(plot.strip_padding));
            } else {
                let part = MarginPart::from(plot.strip_padding);
                let base_part = MarginPart::from(b.strip_padding);
                if let Some(diff) = margin_part_diff(&part, &base_part, full) {
                    w.scalar("padding", &fmt_margin_part(diff));
                }
            }
            w.close_map("strip", opened, Empty::Omit);
        }
    }
    if full || plot.geom != b.geom {
        emit_geom(w, &plot.geom, &b.geom, full);
    }
}
