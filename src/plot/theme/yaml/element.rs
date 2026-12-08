//! Parsers for the three element types and the `Element<T>` slot
//! wrapper, including the `blank` spelling and `RectElement`'s
//! per-side `sides` block.

use serde_yaml::Value;

use super::error::{Result, ThemeYamlError};
use super::scalar;
use super::value::{Map, Taken};
use crate::plot::theme::{
    Element, FontSpec, Length, LineElement, LineStyle, MarginPart, Palette, RectElement,
    TextElement, ThemeColor,
};
use crate::style_vocab::LinetypeStep;
use std::sync::Arc;

/// The per-field cascade the element types share — `self` over
/// `parent`, with `None` fields falling through.
pub(crate) trait Cascade: Sized + Default + Clone {
    /// Merge `self` over `parent`, per field.
    fn cascade(&self, parent: &Self) -> Self;
}

impl Cascade for TextElement {
    fn cascade(&self, parent: &Self) -> Self {
        TextElement::cascade(self, parent)
    }
}

impl Cascade for LineElement {
    fn cascade(&self, parent: &Self) -> Self {
        LineElement::cascade(self, parent)
    }
}

impl Cascade for RectElement {
    fn cascade(&self, parent: &Self) -> Self {
        RectElement::cascade(self, parent)
    }
}

/// A parsed sparse element plus the fields a `null` (or `none`, on a
/// color) cleared. The resets apply *after* the per-field cascade,
/// which reads `None` as "no opinion" and would otherwise fall
/// through to the base's value.
pub(crate) struct Sparse<T> {
    /// The sparse element: only keys with a value are `Some`.
    pub(crate) value: T,
    /// Fields `null` cleared, by YAML key.
    resets: Vec<&'static str>,
    /// `font` sub-fields `null` cleared, by YAML key.
    font_resets: Vec<&'static str>,
}

impl<T: Cascade> Sparse<T> {
    /// Wrap a parsed element with its reset lists.
    fn new(value: T, resets: Vec<&'static str>, font_resets: Vec<&'static str>) -> Self {
        Self {
            value,
            resets,
            font_resets,
        }
    }
}

/// Field-level reset application — the `field: null` spelling.
pub(crate) trait Resettable: Cascade {
    /// Clear `field` (a YAML key) back to `None`, dropping whatever
    /// the cascade supplied.
    fn reset(&mut self, field: &'static str);
    /// Clear a `font` sub-field; only `TextElement` carries a font.
    fn reset_font(&mut self, _field: &'static str) {}
}

impl Resettable for TextElement {
    fn reset(&mut self, field: &'static str) {
        match field {
            "font" => self.font = FontSpec::default(),
            "color" => self.color = None,
            "size" => self.size_pt = None,
            "align" => self.align = None,
            "valign" => self.valign = None,
            "angle" => self.angle = None,
            "lineheight" => self.lineheight = None,
            "tracking" => self.tracking = None,
            "underline" => self.underline = None,
            "strikethrough" => self.strikethrough = None,
            "margin" => self.margin = None,
            "text_stroke" => self.text_stroke = None,
            "text_linewidth" => self.text_linewidth_pt = None,
            "markdown" => self.markdown = None,
            _ => unreachable!("the parser records only these keys"),
        }
    }

    fn reset_font(&mut self, field: &'static str) {
        match field {
            "family" => self.font.family = None,
            "weight" => self.font.weight = None,
            "width" => self.font.width = None,
            "style" => self.font.style = None,
            _ => unreachable!("the parser records only these keys"),
        }
    }
}

impl Resettable for LineElement {
    fn reset(&mut self, field: &'static str) {
        match field {
            "color" => self.color = None,
            "width" => self.linewidth_pt = None,
            "linetype" => self.linetype = None,
            "style" => self.style = None,
            "cap" => self.cap = None,
            "join" => self.join = None,
            _ => unreachable!("the parser records only these keys"),
        }
    }
}

impl Resettable for RectElement {
    fn reset(&mut self, field: &'static str) {
        match field {
            "fill" => self.fill = None,
            "color" => self.color = None,
            "width" => self.linewidth_pt = None,
            "linetype" => self.linetype = None,
            "style" => self.style = None,
            "corner_radius" => self.corner_radius = None,
            _ => unreachable!("the parser records only these keys"),
        }
    }
}

/// Cascade a parsed sparse element over `parent`, then apply its
/// resets.
pub(crate) fn apply_sparse<T: Resettable>(sparse: Sparse<T>, parent: &T) -> T {
    let mut merged = sparse.value.cascade(parent);
    for field in sparse.resets {
        merged.reset(field);
    }
    for field in sparse.font_resets {
        merged.reset_font(field);
    }
    merged
}

/// Read one resettable field: `null` records a reset, a value parses.
/// Returns the parsed value; a reset records into `resets` and reads
/// as `None`, indistinguishable from absence at this stage — the
/// difference lands when the resets apply post-cascade.
fn take<T>(
    map: &mut Map,
    resets: &mut Vec<&'static str>,
    path: &str,
    key: &'static str,
    parse: impl FnOnce(&Value, &str) -> Result<T>,
) -> Result<Option<T>> {
    match map.take_resettable(key)? {
        Taken::Absent => Ok(None),
        Taken::Reset => {
            resets.push(key);
            Ok(None)
        }
        Taken::Value(v) => Ok(Some(parse(v, &format!("{path}.{key}"))?)),
    }
}

/// A color field: `none` and `null` both reset (the explicit
/// no-color); anything else parses as a color.
fn take_color(
    map: &mut Map,
    resets: &mut Vec<&'static str>,
    path: &str,
    key: &'static str,
    palette: &Palette,
) -> Result<Option<ThemeColor>> {
    match take(map, resets, path, key, |v, p| {
        scalar::parse_color_or_none(v, palette, p)
    })? {
        Some(Some(c)) => Ok(Some(c)),
        Some(None) => {
            resets.push(key);
            Ok(None)
        }
        None => Ok(None),
    }
}

/// Merge a YAML value into an element slot: `blank` hides the slot;
/// `inherit` resets it to `Element::Inherit` (a no-op against a base
/// that already leaves it `Inherit` — the spelling exists so an
/// override can drop a slot the base sets); a map parses as a sparse
/// element and cascades per-field over the slot's current content (an
/// unset or blank slot cascades over the type's empty default, so
/// fields still `None` fall through to the concrete defaults at draw
/// time). A `field: null` entry clears the field the base sets.
pub(crate) fn merge_slot<T: Resettable>(
    slot: &mut Element<T>,
    value: &Value,
    palette: &Palette,
    path: &str,
    parse: impl Fn(&mut Map, &Palette, &str) -> Result<Sparse<T>>,
) -> Result<()> {
    match value {
        Value::String(s) if s == "blank" => {
            *slot = Element::Blank;
            Ok(())
        }
        Value::String(s) if s == "inherit" => {
            *slot = Element::Inherit;
            Ok(())
        }
        Value::Null => Err(ThemeYamlError::at(
            path,
            "null is not meaningful here — omit the key instead",
        )),
        Value::Mapping(_) => {
            let mut map = Map::track(path, value)?;
            let parsed = parse(&mut map, palette, path)?;
            let parent = slot.as_set().cloned().unwrap_or_default();
            *slot = Element::Set(apply_sparse(parsed, &parent));
            Ok(())
        }
        _ => Err(ThemeYamlError::at(
            path,
            "expected `blank`, `inherit` or a map",
        )),
    }
}

/// A sparse `TextElement` from a YAML map.
pub(crate) fn parse_text_element(
    map: &mut Map,
    palette: &Palette,
    path: &str,
) -> Result<Sparse<TextElement>> {
    let mut text = TextElement::default();
    let mut resets = Vec::new();
    let mut font_resets = Vec::new();
    match map.take_resettable("font")? {
        Taken::Absent => {}
        Taken::Reset => resets.push("font"),
        Taken::Value(v) => {
            let font_path = format!("{path}.font");
            let mut font_map = Map::track(&font_path, v)?;
            let (spec, fr) = scalar::parse_font_spec(&mut font_map, &font_path)?;
            text.font = spec;
            font_resets = fr;
        }
    }
    if let Some(c) = take_color(map, &mut resets, path, "color", palette)? {
        text.color = Some(c);
    }
    if let Some(x) = take(map, &mut resets, path, "size", scalar::parse_length)? {
        text.size_pt = Some(x);
    }
    if let Some(x) = take(map, &mut resets, path, "align", scalar::parse_halign)? {
        text.align = Some(x);
    }
    if let Some(x) = take(map, &mut resets, path, "valign", scalar::parse_valign)? {
        text.valign = Some(x);
    }
    if let Some(x) = take(map, &mut resets, path, "angle", scalar::parse_rotation)? {
        text.angle = Some(x);
    }
    if let Some(x) = take(map, &mut resets, path, "lineheight", scalar::parse_length)? {
        text.lineheight = Some(x);
    }
    if let Some(x) = take(map, &mut resets, path, "tracking", scalar::parse_length)? {
        text.tracking = Some(x);
    }
    if let Some(x) = take(map, &mut resets, path, "underline", scalar::parse_bool)? {
        text.underline = Some(x);
    }
    if let Some(x) = take(map, &mut resets, path, "strikethrough", scalar::parse_bool)? {
        text.strikethrough = Some(x);
    }
    if let Some(x) = take(map, &mut resets, path, "margin", scalar::parse_margin_part)? {
        text.margin = Some(x);
    }
    if let Some(c) = take_color(map, &mut resets, path, "text_stroke", palette)? {
        text.text_stroke = Some(c);
    }
    if let Some(x) = take(
        map,
        &mut resets,
        path,
        "text_linewidth",
        scalar::parse_length,
    )? {
        text.text_linewidth_pt = Some(x);
    }
    if let Some(x) = take(map, &mut resets, path, "markdown", scalar::parse_bool)? {
        text.markdown = Some(x);
    }
    map.finish()?;
    Ok(Sparse::new(text, resets, font_resets))
}

/// A sparse `LineElement` from a YAML map.
pub(crate) fn parse_line_element(
    map: &mut Map,
    palette: &Palette,
    path: &str,
) -> Result<Sparse<LineElement>> {
    let mut line = LineElement::default();
    let mut resets = Vec::new();
    if let Some(c) = take_color(map, &mut resets, path, "color", palette)? {
        line.color = Some(c);
    }
    if let Some(x) = take(map, &mut resets, path, "width", scalar::parse_length)? {
        line.linewidth_pt = Some(x);
    }
    if let Some(x) = take(map, &mut resets, path, "linetype", scalar::parse_linetype)? {
        line.linetype = Some(x);
    }
    if let Some(x) = take(map, &mut resets, path, "style", scalar::parse_line_style)? {
        line.style = Some(x);
    }
    if let Some(x) = take(map, &mut resets, path, "cap", scalar::parse_cap)? {
        line.cap = Some(x);
    }
    if let Some(x) = take(map, &mut resets, path, "join", scalar::parse_join)? {
        line.join = Some(x);
    }
    map.finish()?;
    Ok(Sparse::new(line, resets, Vec::new()))
}

/// Per-side border overrides collected from a `sides` block. Each
/// array is set on the element only when at least one of its sides
/// was given, so a width-only override leaves the other arrays
/// untouched rather than replacing them with all-`None` arrays.
#[derive(Default)]
struct Sides {
    widths: [Option<Length>; 4],
    colors: [Option<ThemeColor>; 4],
    linetypes: [Option<Arc<[LinetypeStep]>>; 4],
    styles: [Option<LineStyle>; 4],
    any_width: bool,
    any_color: bool,
    any_linetype: bool,
    any_style: bool,
}

impl Sides {
    fn set_width(&mut self, i: usize, v: Length) {
        self.widths[i] = Some(v);
        self.any_width = true;
    }
    fn set_color(&mut self, i: usize, v: ThemeColor) {
        self.colors[i] = Some(v);
        self.any_color = true;
    }
    fn set_linetype(&mut self, i: usize, v: Arc<[LinetypeStep]>) {
        self.linetypes[i] = Some(v);
        self.any_linetype = true;
    }
    fn set_style(&mut self, i: usize, v: LineStyle) {
        self.styles[i] = Some(v);
        self.any_style = true;
    }

    /// Apply the collected sides onto `rect`.
    fn apply(self, rect: &mut RectElement) {
        if self.any_width {
            rect.border_widths_pt = Some(self.widths);
        }
        if self.any_color {
            rect.border_colors = Some(self.colors);
        }
        if self.any_linetype {
            rect.border_linetypes = Some(self.linetypes);
        }
        if self.any_style {
            rect.border_styles = Some(self.styles);
        }
    }
}

/// A margin-style shorthand of per-side values inside `sides`:
/// `width: [0, 1pt]`, expanded in `[top, right, bottom, left]` order.
fn sides_shorthand<T: Clone>(
    value: &Value,
    path: &str,
    one: impl Fn(&Value, &str) -> Result<T>,
    mut set: impl FnMut(usize, T),
) -> Result<()> {
    let values: Vec<T> = match value {
        Value::Sequence(seq) => {
            if seq.is_empty() || seq.len() > 4 {
                return Err(ThemeYamlError::at(
                    path,
                    "a per-side shorthand takes 1 to 4 entries",
                ));
            }
            let mut out = Vec::with_capacity(seq.len());
            for (i, v) in seq.iter().enumerate() {
                out.push(one(v, &format!("{path}[{i}]"))?);
            }
            out
        }
        scalar => vec![one(scalar, path)?],
    };
    let order: [usize; 4] = match values.len() {
        1 => [0, 0, 0, 0],
        2 => [0, 1, 0, 1],
        3 => [0, 1, 2, 1],
        _ => [0, 1, 2, 3],
    };
    for (side, &vi) in order.iter().enumerate() {
        set(side, values[vi].clone());
    }
    Ok(())
}

/// A sparse `RectElement` from a YAML map, including the per-side
/// `sides` border overrides.
pub(crate) fn parse_rect_element(
    map: &mut Map,
    palette: &Palette,
    path: &str,
) -> Result<Sparse<RectElement>> {
    let mut rect = RectElement::default();
    let mut resets = Vec::new();
    let mut sides = Sides::default();
    let side_color = |v: &Value, p: &str| -> Result<ThemeColor> {
        scalar::parse_color_or_none(v, palette, p)?.ok_or_else(|| {
            ThemeYamlError::at(
                p,
                "`none` is not meaningful on a border side — omit `color` to keep the element's border color",
            )
        })
    };
    if let Some(c) = take_color(map, &mut resets, path, "fill", palette)? {
        rect.fill = Some(c);
    }
    // `color` / `width` / `style` take a 1–4 entry list as the per-side
    // shorthand, exactly like under `sides:`. `linetype` does not: a
    // sequence there is an inline dash pattern.
    match map.take_resettable("color")? {
        Taken::Absent => {}
        Taken::Reset => resets.push("color"),
        Taken::Value(v @ Value::Sequence(_)) => {
            sides_shorthand(v, &format!("{path}.color"), side_color, |i, c| {
                sides.set_color(i, c)
            })?
        }
        Taken::Value(v) => {
            if let Some(c) = scalar::parse_color_or_none(v, palette, &format!("{path}.color"))? {
                rect.color = Some(c);
            } else {
                resets.push("color");
            }
        }
    }
    match map.take_resettable("width")? {
        Taken::Absent => {}
        Taken::Reset => resets.push("width"),
        Taken::Value(v @ Value::Sequence(_)) => {
            sides_shorthand(v, &format!("{path}.width"), scalar::parse_length, |i, x| {
                sides.set_width(i, x)
            })?
        }
        Taken::Value(v) => {
            rect.linewidth_pt = Some(scalar::parse_length(v, &format!("{path}.width"))?)
        }
    }
    if let Some(x) = take(map, &mut resets, path, "linetype", scalar::parse_linetype)? {
        rect.linetype = Some(x);
    }
    match map.take_resettable("style")? {
        Taken::Absent => {}
        Taken::Reset => resets.push("style"),
        Taken::Value(v @ Value::Sequence(_)) => sides_shorthand(
            v,
            &format!("{path}.style"),
            scalar::parse_line_style,
            |i, x| sides.set_style(i, x),
        )?,
        Taken::Value(v) => {
            rect.style = Some(scalar::parse_line_style(v, &format!("{path}.style"))?)
        }
    }
    if let Some(x) = take(
        map,
        &mut resets,
        path,
        "corner_radius",
        scalar::parse_length,
    )? {
        rect.corner_radius = Some(x);
    }
    if let Some(v) = map.take("sides")? {
        let p = format!("{path}.sides");
        let mut sides_map = Map::track(&p, v)?;
        for (i, side) in ["top", "right", "bottom", "left"].iter().enumerate() {
            if let Some(side_value) = sides_map.take(side)? {
                let sp = format!("{p}.{side}");
                // `blank` on a side suppresses that border: an explicit
                // zero width.
                if let Value::String(s) = side_value {
                    if s == "blank" {
                        sides.set_width(i, Length::Abs(0.0));
                        continue;
                    }
                }
                let mut side_map = Map::track(&sp, side_value)?;
                if let Some(w) = side_map.take("width")? {
                    sides.set_width(i, scalar::parse_length(w, &format!("{sp}.width"))?);
                }
                if let Some(c) = side_map.take("color")? {
                    let c = side_color(c, &format!("{sp}.color"))?;
                    sides.set_color(i, c);
                }
                if let Some(l) = side_map.take("linetype")? {
                    sides.set_linetype(i, scalar::parse_linetype(l, &format!("{sp}.linetype"))?);
                }
                if let Some(s) = side_map.take("style")? {
                    sides.set_style(i, scalar::parse_line_style(s, &format!("{sp}.style"))?);
                }
                side_map.finish()?;
            }
        }
        // Margin-style shorthands for each border field.
        if let Some(w) = sides_map.take("width")? {
            sides_shorthand(w, &format!("{p}.width"), scalar::parse_length, |i, v| {
                sides.set_width(i, v)
            })?;
        }
        if let Some(c) = sides_map.take("color")? {
            sides_shorthand(c, &format!("{p}.color"), side_color, |i, v| {
                sides.set_color(i, v)
            })?;
        }
        if let Some(l) = sides_map.take("linetype")? {
            sides_shorthand(
                l,
                &format!("{p}.linetype"),
                scalar::parse_linetype,
                |i, v| sides.set_linetype(i, v),
            )?;
        }
        if let Some(s) = sides_map.take("style")? {
            sides_shorthand(
                s,
                &format!("{p}.style"),
                scalar::parse_line_style,
                |i, v| sides.set_style(i, v),
            )?;
        }
        sides_map.finish()?;
    }
    sides.apply(&mut rect);
    map.finish()?;
    Ok(Sparse::new(rect, resets, Vec::new()))
}

/// Parse a margin override and collapse it onto a concrete base — for
/// slots that carry a concrete `Margin` internally.
pub(crate) fn parse_margin_over(
    base: crate::plot::theme::Margin,
    value: &Value,
    path: &str,
) -> Result<crate::plot::theme::Margin> {
    let part: MarginPart = scalar::parse_margin_part(value, path)?;
    Ok(part.collapse(base))
}
