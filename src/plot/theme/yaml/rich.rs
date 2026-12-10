//! The `rich_text` section: a base choice plus a selector →
//! `StyleDelta` map, parsed into a sparse [`RichTextSheetPart`] —
//! entries overlay the sheet in place where the part lands, per
//! field. A selector margin / padding / border-width shorthand is
//! wholesale per entry: omitted sides read as zero, since the base
//! entry they would fill from isn't known at parse time.

use serde_yaml::Value;

use super::error::{Result, ThemeYamlError};
use super::scalar;
use super::value::{self, as_f64, as_str, Map};
use crate::plot::theme::{Palette, ThemePart};
use crate::text::rich::length::{FieldSet, LengthSpec, RichMargin, StyleField};
use crate::text::rich::{Direction, RichTextSheetBase, RichTextSheetPart, StyleDelta};
use crate::text::FontFeatureSetting;

/// The `rich_text` block: `base: inherit | default | empty` and a
/// `selectors` map whose entries overlay the base per field (`none`
/// removes one where the part lands). Selector margins, paddings and
/// border widths are wholesale per entry: a partial shorthand fills
/// its omitted sides with zero, since the base entry it would read
/// them from isn't known until the part is applied.
pub(crate) fn parse_rich_text(
    part: &mut ThemePart,
    value: &Value,
    palette: &Palette,
) -> Result<()> {
    let mut map = Map::track("rich_text", value)?;
    let base = match map.take("base")? {
        None => RichTextSheetBase::Inherit,
        Some(v) => match as_str(v, "rich_text.base")? {
            "inherit" => RichTextSheetBase::Inherit,
            "default" => RichTextSheetBase::Default,
            "empty" => RichTextSheetBase::Empty,
            other => {
                return Err(ThemeYamlError::at(
                    "rich_text.base",
                    format!("unknown base `{other}` (expected inherit, default or empty)"),
                ))
            }
        },
    };
    let mut entries: std::collections::HashMap<String, Option<StyleDelta>> =
        std::collections::HashMap::new();

    if let Some(selectors) = map.take("selectors")? {
        let Value::Mapping(selector_map) = selectors else {
            return Err(ThemeYamlError::at("rich_text.selectors", "expected a map"));
        };
        // Custom selectors are legitimate (a host resolves its own
        // names), but a near-miss of a reserved markdown selector is
        // a typo — fail fast, the way unknown keys do.
        let reserved: Vec<String> = crate::text::rich::RichTextStyleSheet::new()
            .iter()
            .map(|(name, _)| name.to_string())
            .collect();
        for (k, delta) in selector_map {
            let name = k
                .as_str()
                .ok_or_else(|| ThemeYamlError::at("rich_text.selectors", "non-string selector"))?;
            let path = format!("rich_text.selectors.{name}");
            if !reserved.iter().any(|r| r == name) {
                if let Some(close) = value::nearest(name, reserved.iter().map(String::as_str)) {
                    return Err(ThemeYamlError::at(
                        &path,
                        format!("unknown selector `{name}` — did you mean `{close}`?"),
                    ));
                }
            }
            if matches!(delta, Value::String(s) if s == "none") {
                entries.insert(name.to_string(), None);
                continue;
            }
            if matches!(delta, Value::Null) {
                return Err(ThemeYamlError::at(
                    path,
                    "null is not meaningful here — use `none` to remove a selector where \
                     the part lands",
                ));
            }
            let mut delta_map = Map::track(&path, delta)?;
            let parsed = parse_style_delta(&mut delta_map, palette, &path, &StyleDelta::empty())?;
            entries.insert(name.to_string(), Some(parsed));
        }
    }
    map.finish()?;

    part.rich_text = Some(RichTextSheetPart { base, entries });
    Ok(())
}

/// A sparse `StyleDelta` from a selector map. Rich margins are
/// concrete four-sided values, so a partial shorthand (`{ bottom:
/// 1rem }`, `[0, 0, inherit, 0]`) fills its omitted sides from
/// `existing` — the default-sheet entry a full document parses
/// against, or `StyleDelta::empty()` for a part (omitted sides read
/// as zero there, since the base entry they would overlay isn't
/// known until the part lands).
fn parse_style_delta(
    map: &mut Map,
    palette: &Palette,
    path: &str,
    existing: &StyleDelta,
) -> Result<StyleDelta> {
    let mut delta = StyleDelta::empty();
    let mut margin_sides: Option<[Option<LengthSpec>; 4]> = None;
    let mut padding_sides: Option<[Option<LengthSpec>; 4]> = None;
    let mut border_width_sides: Option<[Option<LengthSpec>; 4]> = None;

    if let Some(v) = map.take("family")? {
        delta.family = Some(as_str(v, &format!("{path}.family"))?.to_string());
    }
    if let Some(v) = map.take("weight")? {
        delta.weight = Some(scalar::parse_weight(v, &format!("{path}.weight"))?);
    }
    if let Some(v) = map.take("italic")? {
        delta.italic = Some(scalar::parse_bool(v, &format!("{path}.italic"))?);
    }
    if let Some(v) = map.take("width")? {
        delta.width = Some(as_f64(v, &format!("{path}.width"))? as f32);
    }
    if let Some(v) = map.take("size")? {
        delta.size = Some(scalar::parse_length_spec(v, &format!("{path}.size"))?);
    }
    if let Some(v) = map.take("color")? {
        if matches!(v, Value::String(s) if s == "none") {
            return Err(ThemeYamlError::at(
                format!("{path}.color"),
                "rich-text fields have no reset spelling — omit the key instead",
            ));
        }
        delta.color = scalar::parse_color_or_none(v, palette, &format!("{path}.color"))?;
    }
    if let Some(v) = map.take("tracking")? {
        delta.tracking = Some(as_f64(v, &format!("{path}.tracking"))? as f32);
    }
    if let Some(v) = map.take("underline")? {
        delta.underline = Some(scalar::parse_bool(v, &format!("{path}.underline"))?);
    }
    if let Some(v) = map.take("strikethrough")? {
        delta.strikethrough = Some(scalar::parse_bool(v, &format!("{path}.strikethrough"))?);
    }
    if let Some(v) = map.take("baseline")? {
        delta.baseline = Some(scalar::parse_length_spec(v, &format!("{path}.baseline"))?);
    }
    if let Some(v) = map.take("text_stroke")? {
        if matches!(v, Value::String(s) if s == "none") {
            return Err(ThemeYamlError::at(
                format!("{path}.text_stroke"),
                "rich-text fields have no reset spelling — omit the key instead",
            ));
        }
        delta.text_stroke =
            scalar::parse_color_or_none(v, palette, &format!("{path}.text_stroke"))?;
    }
    if let Some(v) = map.take("text_stroke_width")? {
        delta.text_stroke_width = Some(scalar::parse_length_spec(
            v,
            &format!("{path}.text_stroke_width"),
        )?);
    }
    if let Some(v) = map.take("features")? {
        let p = format!("{path}.features");
        let Value::Mapping(feature_map) = v else {
            return Err(ThemeYamlError::at(&p, "expected a map"));
        };
        let mut features = Vec::with_capacity(feature_map.len());
        for (k, fv) in feature_map {
            let name = k
                .as_str()
                .ok_or_else(|| ThemeYamlError::at(&p, "non-string feature tag"))?;
            let bytes = name.as_bytes();
            if bytes.len() != 4 {
                return Err(ThemeYamlError::at(
                    format!("{p}.{name}"),
                    "OpenType tags are exactly 4 characters",
                ));
            }
            let value = match fv {
                Value::Bool(b) => u16::from(*b),
                Value::Number(_) => {
                    let v = value::as_f64(fv, &format!("{p}.{name}"))?;
                    if v.fract() != 0.0 || v < 0.0 || v > u16::MAX as f64 {
                        return Err(ThemeYamlError::at(
                            format!("{p}.{name}"),
                            "feature values are integers in 0..=65535",
                        ));
                    }
                    v as u16
                }
                _ => {
                    return Err(ThemeYamlError::at(
                        format!("{p}.{name}"),
                        "expected true, false or a number",
                    ))
                }
            };
            features.push(FontFeatureSetting {
                tag: [bytes[0], bytes[1], bytes[2], bytes[3]],
                value,
            });
        }
        delta.features = Some(features);
    }
    if let Some(v) = map.take("lineheight")? {
        delta.lineheight = Some(scalar::parse_lineheight_spec(
            v,
            &format!("{path}.lineheight"),
        )?);
    }
    if let Some(v) = map.take("align")? {
        delta.align = Some(scalar::parse_halign(v, &format!("{path}.align"))?);
    }
    if let Some(v) = map.take("text_direction")? {
        delta.text_direction = Some(match as_str(v, &format!("{path}.text_direction"))? {
            "auto" => Direction::Auto,
            "ltr" => Direction::Ltr,
            "rtl" => Direction::Rtl,
            other => {
                return Err(ThemeYamlError::at(
                    format!("{path}.text_direction"),
                    format!("unknown direction `{other}` (expected auto, ltr or rtl)"),
                ))
            }
        });
    }
    if let Some(v) = map.take("indent")? {
        delta.indent = Some(scalar::parse_length_spec(v, &format!("{path}.indent"))?);
    }
    if let Some(v) = map.take("hanging")? {
        delta.hanging = Some(scalar::parse_length_spec(v, &format!("{path}.hanging"))?);
    }
    if let Some(v) = map.take("margin")? {
        margin_sides = Some(scalar::parse_rich_sides(v, &format!("{path}.margin"))?);
    }
    if let Some(v) = map.take("padding")? {
        padding_sides = Some(scalar::parse_rich_sides(v, &format!("{path}.padding"))?);
    }
    if let Some(v) = map.take("background")? {
        if matches!(v, Value::String(s) if s == "none") {
            return Err(ThemeYamlError::at(
                format!("{path}.background"),
                "rich-text fields have no reset spelling — omit the key instead",
            ));
        }
        delta.background = scalar::parse_color_or_none(v, palette, &format!("{path}.background"))?;
    }
    if let Some(v) = map.take("border_color")? {
        delta.border_color =
            scalar::parse_color_or_none(v, palette, &format!("{path}.border_color"))?;
    }
    if let Some(v) = map.take("border_width")? {
        border_width_sides = Some(scalar::parse_rich_sides(
            v,
            &format!("{path}.border_width"),
        )?);
    }
    if let Some(v) = map.take("border_radius")? {
        delta.border_radius = Some(scalar::parse_length_spec(
            v,
            &format!("{path}.border_radius"),
        )?);
    }
    if let Some(v) = map.take("border_type")? {
        delta.border_type = Some(scalar::parse_linetype(v, &format!("{path}.border_type"))?);
    }
    if let Some(v) = map.take("bullet")? {
        let p = format!("{path}.bullet");
        let Value::Sequence(items) = v else {
            return Err(ThemeYamlError::at(&p, "expected a list of marker strings"));
        };
        let mut bullets = Vec::with_capacity(items.len());
        for (i, item) in items.iter().enumerate() {
            bullets.push(as_str(item, &format!("{p}[{i}]"))?.to_string());
        }
        delta.bullet = Some(bullets);
    }
    if let Some(v) = map.take("skip_inherit")? {
        let p = format!("{path}.skip_inherit");
        let Value::Sequence(items) = v else {
            return Err(ThemeYamlError::at(&p, "expected a list of field names"));
        };
        let mut fields = Vec::with_capacity(items.len());
        for (i, item) in items.iter().enumerate() {
            fields.push(parse_style_field(item, &format!("{p}[{i}]"))?);
        }
        delta.skip_inherit = FieldSet::of(&fields);
    }
    map.finish()?;

    // Fold each partial shorthand into a concrete margin, reading
    // omitted sides from the existing entry (zero when it doesn't
    // set the field).
    if let Some(sides) = margin_sides {
        delta.margin = Some(fold_sides(sides, existing.margin));
    }
    if let Some(sides) = padding_sides {
        delta.padding = Some(fold_sides(sides, existing.padding));
    }
    if let Some(sides) = border_width_sides {
        delta.border_width = Some(fold_sides(sides, existing.border_width));
    }
    Ok(delta)
}

/// A concrete `RichMargin` from sparse sides, filling unset sides
/// from `base` (zero when `None`).
fn fold_sides(sides: [Option<LengthSpec>; 4], base: Option<RichMargin>) -> RichMargin {
    let base = base.unwrap_or(RichMargin::ZERO);
    RichMargin::new(
        sides[0].unwrap_or(base.top),
        sides[1].unwrap_or(base.right),
        sides[2].unwrap_or(base.bottom),
        sides[3].unwrap_or(base.left),
    )
}

/// A `skip_inherit` field name.
fn parse_style_field(value: &Value, path: &str) -> Result<StyleField> {
    let name = as_str(value, path)?;
    match name {
        "family" => Ok(StyleField::Family),
        "weight" => Ok(StyleField::Weight),
        "italic" => Ok(StyleField::Italic),
        "width" => Ok(StyleField::Width),
        "size" => Ok(StyleField::Size),
        "color" => Ok(StyleField::Color),
        "tracking" => Ok(StyleField::Tracking),
        "underline" => Ok(StyleField::Underline),
        "strikethrough" => Ok(StyleField::Strikethrough),
        "baseline" => Ok(StyleField::Baseline),
        "text_stroke" => Ok(StyleField::TextStroke),
        "text_stroke_width" => Ok(StyleField::TextStrokeWidth),
        "lineheight" => Ok(StyleField::LineHeight),
        "align" => Ok(StyleField::Align),
        "indent" => Ok(StyleField::Indent),
        "hanging" => Ok(StyleField::Hanging),
        "margin" => Ok(StyleField::Margin),
        "padding" => Ok(StyleField::Padding),
        "background" => Ok(StyleField::Background),
        "border_color" => Ok(StyleField::BorderColor),
        "border_width" => Ok(StyleField::BorderWidth),
        "border_radius" => Ok(StyleField::BorderRadius),
        "bullet" => Ok(StyleField::Bullet),
        _ => Err(ThemeYamlError::at(
            path,
            format!("unknown style field `{name}`"),
        )),
    }
}
