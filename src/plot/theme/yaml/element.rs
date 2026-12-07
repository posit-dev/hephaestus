//! Parsers for the three element types and the `Element<T>` slot
//! wrapper, including the `blank` spelling and `RectElement`'s
//! per-side `sides` block.

use serde_yaml::Value;

use super::error::{Result, ThemeYamlError};
use super::scalar;
use super::value::Map;
use crate::plot::theme::{
    Element, Length, LineElement, LineStyle, MarginPart, Palette, RectElement, TextElement,
    ThemeColor,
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

/// Merge a YAML value into an element slot: `blank` hides the slot;
/// `inherit` resets it to `Element::Inherit` (a no-op against a base
/// that already leaves it `Inherit` — the spelling exists so an
/// override can drop a slot the base sets); a map parses as a sparse
/// element and cascades per-field over the slot's current content (an
/// unset or blank slot cascades over the type's empty default, so
/// fields still `None` fall through to the concrete defaults at draw
/// time).
pub(crate) fn merge_slot<T: Cascade>(
    slot: &mut Element<T>,
    value: &Value,
    palette: &Palette,
    path: &str,
    parse: impl Fn(&mut Map, &Palette, &str) -> Result<T>,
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
            *slot = Element::Set(parsed.cascade(&parent));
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
) -> Result<TextElement> {
    let mut text = TextElement::default();
    if let Some(v) = map.take("font")? {
        let mut font_map = Map::track(&format!("{path}.font"), v)?;
        text.font = scalar::parse_font_spec(&mut font_map, &format!("{path}.font"))?;
    }
    if let Some(v) = map.take("color")? {
        text.color = scalar::parse_color_or_none(v, palette, &format!("{path}.color"))?;
    }
    if let Some(v) = map.take("size")? {
        text.size_pt = Some(scalar::parse_length(v, &format!("{path}.size"))?);
    }
    if let Some(v) = map.take("align")? {
        text.align = Some(scalar::parse_halign(v, &format!("{path}.align"))?);
    }
    if let Some(v) = map.take("valign")? {
        text.valign = Some(scalar::parse_valign(v, &format!("{path}.valign"))?);
    }
    if let Some(v) = map.take("angle")? {
        text.angle = Some(scalar::parse_rotation(v, &format!("{path}.angle"))?);
    }
    if let Some(v) = map.take("lineheight")? {
        text.lineheight = Some(scalar::parse_length(v, &format!("{path}.lineheight"))?);
    }
    if let Some(v) = map.take("tracking")? {
        text.tracking = Some(scalar::parse_length(v, &format!("{path}.tracking"))?);
    }
    if let Some(v) = map.take("underline")? {
        text.underline = Some(scalar::parse_bool(v, &format!("{path}.underline"))?);
    }
    if let Some(v) = map.take("strikethrough")? {
        text.strikethrough = Some(scalar::parse_bool(v, &format!("{path}.strikethrough"))?);
    }
    if let Some(v) = map.take("margin")? {
        text.margin = Some(scalar::parse_margin_part(v, &format!("{path}.margin"))?);
    }
    if let Some(v) = map.take("text_stroke")? {
        text.text_stroke = scalar::parse_color_or_none(v, palette, &format!("{path}.text_stroke"))?;
    }
    if let Some(v) = map.take("text_linewidth")? {
        text.text_linewidth_pt = Some(scalar::parse_length(v, &format!("{path}.text_linewidth"))?);
    }
    if let Some(v) = map.take("markdown")? {
        text.markdown = Some(scalar::parse_bool(v, &format!("{path}.markdown"))?);
    }
    map.finish()?;
    Ok(text)
}

/// A sparse `LineElement` from a YAML map.
pub(crate) fn parse_line_element(
    map: &mut Map,
    palette: &Palette,
    path: &str,
) -> Result<LineElement> {
    let mut line = LineElement::default();
    if let Some(v) = map.take("color")? {
        line.color = scalar::parse_color_or_none(v, palette, &format!("{path}.color"))?;
    }
    if let Some(v) = map.take("width")? {
        line.linewidth_pt = Some(scalar::parse_length(v, &format!("{path}.width"))?);
    }
    if let Some(v) = map.take("linetype")? {
        line.linetype = Some(scalar::parse_linetype(v, &format!("{path}.linetype"))?);
    }
    if let Some(v) = map.take("style")? {
        line.style = Some(scalar::parse_line_style(v, &format!("{path}.style"))?);
    }
    if let Some(v) = map.take("cap")? {
        line.cap = Some(scalar::parse_cap(v, &format!("{path}.cap"))?);
    }
    if let Some(v) = map.take("join")? {
        line.join = Some(scalar::parse_join(v, &format!("{path}.join"))?);
    }
    map.finish()?;
    Ok(line)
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
) -> Result<RectElement> {
    let mut rect = RectElement::default();
    if let Some(v) = map.take("fill")? {
        rect.fill = scalar::parse_color_or_none(v, palette, &format!("{path}.fill"))?;
    }
    if let Some(v) = map.take("color")? {
        rect.color = scalar::parse_color_or_none(v, palette, &format!("{path}.color"))?;
    }
    if let Some(v) = map.take("width")? {
        rect.linewidth_pt = Some(scalar::parse_length(v, &format!("{path}.width"))?);
    }
    if let Some(v) = map.take("linetype")? {
        rect.linetype = Some(scalar::parse_linetype(v, &format!("{path}.linetype"))?);
    }
    if let Some(v) = map.take("style")? {
        rect.style = Some(scalar::parse_line_style(v, &format!("{path}.style"))?);
    }
    if let Some(v) = map.take("corner_radius")? {
        rect.corner_radius = Some(scalar::parse_length(v, &format!("{path}.corner_radius"))?);
    }
    if let Some(v) = map.take("sides")? {
        let p = format!("{path}.sides");
        let mut sides_map = Map::track(&p, v)?;
        let mut sides = Sides::default();
        for (i, side) in ["top", "right", "bottom", "left"].iter().enumerate() {
            if let Some(side_value) = sides_map.take(side)? {
                let sp = format!("{p}.{side}");
                let mut side_map = Map::track(&sp, side_value)?;
                if let Some(w) = side_map.take("width")? {
                    sides.set_width(i, scalar::parse_length(w, &format!("{sp}.width"))?);
                }
                if let Some(c) = side_map.take("color")? {
                    if let Some(c) =
                        scalar::parse_color_or_none(c, palette, &format!("{sp}.color"))?
                    {
                        sides.set_color(i, c);
                    } else {
                        return Err(ThemeYamlError::at(
                            format!("{sp}.color"),
                            "`none` is not meaningful on a border side — use `inherit`",
                        ));
                    }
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
            sides_shorthand(
                c,
                &format!("{p}.color"),
                |v, p| {
                    scalar::parse_color_or_none(v, palette, p)?.ok_or_else(|| {
                        ThemeYamlError::at(p, "`none` is not meaningful on a border side")
                    })
                },
                |i, v| sides.set_color(i, v),
            )?;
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
        sides.apply(&mut rect);
    }
    map.finish()?;
    Ok(rect)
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
