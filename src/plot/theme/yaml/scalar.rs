//! The scalar micro-grammars: lengths (with constant-folding
//! arithmetic), colors, margins, fonts, linetypes, and the small
//! enums. Everything here parses from a `serde_yaml::Value` and
//! attaches the key path to its errors.

use std::sync::Arc;

use serde_yaml::Value;

use super::error::{Result, ThemeYamlError};
use super::value::{self, as_bool, as_f64, as_str, Map, Taken};
use crate::plot::theme::{
    FontFamily, FontSpec, FontStyle, FontWeight, FontWidth, HAlign, Length, LengthAnchor,
    LineStyle, MarginPart, Palette, Rotation, ThemeColor, TitleLocation, VAlign,
};
use crate::stroke::{Cap, Join};
use crate::style_vocab::LinetypeStep;

// ─── Length arithmetic ─────────────────────────────────────────────

/// The unit suffix a subexpression carries. `None` is a bare number —
/// pt in a finished length, a scale factor inside an expression.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unit {
    None,
    Pt,
    X,
    Em,
    Rem,
}

impl Unit {
    fn from_ident(s: &str) -> Option<Unit> {
        match s {
            "pt" => Some(Unit::Pt),
            "x" => Some(Unit::X),
            "em" => Some(Unit::Em),
            "rem" => Some(Unit::Rem),
            _ => None,
        }
    }

    fn suffix(self) -> &'static str {
        match self {
            Unit::None => "",
            Unit::Pt => "pt",
            Unit::X => "x",
            Unit::Em => "em",
            Unit::Rem => "rem",
        }
    }
}

/// A constant-folded subexpression: a value and its unit, plus the
/// root anchor the value scales against when the expression
/// referenced one (`0.5 * text.size` folds to `{ v: 0.5, pt, TextSize }`).
#[derive(Debug, Clone, Copy)]
struct Term {
    v: f64,
    unit: Unit,
    anchor: Option<LengthAnchor>,
}

impl Term {
    fn add(self, other: Term, path: &str) -> Result<Term> {
        if self.unit != other.unit {
            return Err(ThemeYamlError::at(
                path,
                format!(
                    "cannot add `{}…{}` and `{}…{}` — units differ",
                    self.v,
                    self.unit.suffix(),
                    other.v,
                    other.unit.suffix(),
                ),
            ));
        }
        if self.anchor != other.anchor {
            return Err(ThemeYamlError::at(
                path,
                "a root reference can only be scaled — not added to a different quantity",
            ));
        }
        Ok(Term {
            v: self.v + other.v,
            unit: self.unit,
            anchor: self.anchor,
        })
    }

    fn mul(self, other: Term, path: &str) -> Result<Term> {
        let unit = match (self.unit, other.unit) {
            (Unit::None, u) | (u, Unit::None) => u,
            _ => {
                return Err(ThemeYamlError::at(
                    path,
                    "cannot multiply two unit-carrying lengths",
                ))
            }
        };
        let anchor = match (self.anchor, other.anchor) {
            (a, None) | (None, a) => a,
            _ => {
                return Err(ThemeYamlError::at(
                    path,
                    "cannot multiply two root references",
                ))
            }
        };
        Ok(Term {
            v: self.v * other.v,
            unit,
            anchor,
        })
    }

    fn div(self, other: Term, path: &str) -> Result<Term> {
        if other.v == 0.0 {
            return Err(ThemeYamlError::at(path, "division by zero"));
        }
        let unit = match (self.unit, other.unit) {
            (u, Unit::None) => u,
            (a, b) if a == b => Unit::None,
            _ => {
                return Err(ThemeYamlError::at(
                    path,
                    "cannot divide unit-carrying lengths of different units",
                ))
            }
        };
        let anchor = match (self.anchor, other.anchor) {
            (a, None) => a,
            // A ratio of two pt quantities — anchor and unit cancel.
            (Some(_), Some(_)) => None,
            (None, Some(_)) => {
                return Err(ThemeYamlError::at(
                    path,
                    "cannot divide by a root reference",
                ))
            }
        };
        Ok(Term {
            v: self.v / other.v,
            unit,
            anchor,
        })
    }
}

/// Recursive-descent parser for the length arithmetic grammar:
/// literals with an optional unit suffix, `+ - * /` and parentheses.
/// Nesting cap for the recursive-descent grammars (lengths, colors):
/// deep enough for anything hand-written, shallow enough that a
/// hostile document cannot overflow the stack — wasm's default stack
/// is 1 MB.
const MAX_PARSE_DEPTH: usize = 32;

struct ExprParser<'a> {
    s: &'a [u8],
    i: usize,
    path: &'a str,
    depth: usize,
}

impl<'a> ExprParser<'a> {
    fn new(s: &'a str, path: &'a str) -> Self {
        Self {
            s: s.as_bytes(),
            i: 0,
            path,
            depth: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }

    fn eat(&mut self, b: u8) -> bool {
        self.skip_ws();
        if self.s.get(self.i) == Some(&b) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn err(&self, message: impl Into<String>) -> ThemeYamlError {
        ThemeYamlError::at(self.path, message)
    }

    fn expr(&mut self) -> Result<Term> {
        let mut lhs = self.term()?;
        loop {
            self.skip_ws();
            if self.eat(b'+') {
                lhs = lhs.add(self.term()?, self.path)?;
            } else if self.eat(b'-') {
                let rhs = self.term()?;
                lhs = lhs.add(
                    Term {
                        v: -rhs.v,
                        unit: rhs.unit,
                        anchor: rhs.anchor,
                    },
                    self.path,
                )?;
            } else {
                return Ok(lhs);
            }
        }
    }

    fn term(&mut self) -> Result<Term> {
        let mut lhs = self.factor()?;
        loop {
            self.skip_ws();
            if self.eat(b'*') {
                lhs = lhs.mul(self.factor()?, self.path)?;
            } else if self.eat(b'/') {
                lhs = lhs.div(self.factor()?, self.path)?;
            } else {
                return Ok(lhs);
            }
        }
    }

    fn factor(&mut self) -> Result<Term> {
        self.skip_ws();
        if self.eat(b'(') {
            self.depth += 1;
            if self.depth > MAX_PARSE_DEPTH {
                return Err(self.err("expression nested too deeply"));
            }
            let t = self.expr();
            self.depth -= 1;
            let t = t?;
            if !self.eat(b')') {
                return Err(self.err("expected `)`"));
            }
            return Ok(t);
        }
        if self.eat(b'-') {
            let t = self.factor()?;
            return Ok(Term { v: -t.v, ..t });
        }
        if self.eat(b'+') {
            return self.factor();
        }
        // A root-anchor reference: a dotted identifier evaluating to
        // the anchor's pt value at draw time.
        if self.s.get(self.i).is_some_and(u8::is_ascii_alphabetic) {
            let start = self.i;
            while self.i < self.s.len()
                && (self.s[self.i].is_ascii_alphanumeric() || self.s[self.i] == b'.')
            {
                self.i += 1;
            }
            let name = std::str::from_utf8(&self.s[start..self.i])
                .map_err(|_| self.err("invalid anchor"))?;
            let anchor = match name {
                "text.size" => LengthAnchor::TextSize,
                "text.lineheight" => LengthAnchor::TextLineheight,
                "line.width" => LengthAnchor::LineWidth,
                _ => {
                    return Err(self.err(format!(
                    "unknown anchor `{name}` (expected text.size, text.lineheight or line.width)"
                )))
                }
            };
            return Ok(Term {
                v: 1.0,
                unit: Unit::Pt,
                anchor: Some(anchor),
            });
        }
        // A number with an optional unit suffix.
        let start = self.i;
        while self.i < self.s.len() {
            let b = self.s[self.i];
            if b.is_ascii_digit() || b == b'.' {
                self.i += 1;
                continue;
            }
            // An exponent needs a digit (possibly after a sign) right
            // after the `e` — otherwise the `e` starts a unit like
            // `em`.
            if (b == b'e' || b == b'E') && self.i > start {
                let rest = &self.s[self.i + 1..];
                let digits = match rest.first() {
                    Some(b'+' | b'-') => &rest[1..],
                    _ => rest,
                };
                if digits.first().is_some_and(u8::is_ascii_digit) {
                    self.i += 1;
                    continue;
                }
            }
            break;
        }
        if self.i == start {
            return Err(self.err(format!(
                "expected a number, found `{}`",
                String::from_utf8_lossy(&self.s[self.i..])
            )));
        }
        let text =
            std::str::from_utf8(&self.s[start..self.i]).map_err(|_| self.err("invalid number"))?;
        let v: f64 = text
            .parse()
            .map_err(|_| self.err(format!("invalid number `{text}`")))?;
        // Optional unit suffix.
        let ustart = self.i;
        while self.i < self.s.len() && self.s[self.i].is_ascii_alphabetic() {
            self.i += 1;
        }
        let unit = if self.i > ustart {
            let name = std::str::from_utf8(&self.s[ustart..self.i])
                .map_err(|_| self.err("invalid unit"))?;
            Unit::from_ident(name).ok_or_else(|| {
                self.err(format!("unknown unit `{name}` (expected pt, x, em or rem)"))
            })?
        } else {
            Unit::None
        };
        Ok(Term {
            v,
            unit,
            anchor: None,
        })
    }

    fn finish(mut self) -> Result<Term> {
        let t = self.expr()?;
        self.skip_ws();
        if self.i != self.s.len() {
            return Err(self.err(format!(
                "unexpected trailing input `{}`",
                String::from_utf8_lossy(&self.s[self.i..])
            )));
        }
        Ok(t)
    }
}

/// Parse a length expression string into a value + unit term.
fn parse_term(text: &str, path: &str) -> Result<Term> {
    let term = ExprParser::new(text, path).finish()?;
    if !term.v.is_finite() {
        return Err(ThemeYamlError::at(path, "length is not finite"));
    }
    Ok(term)
}

/// A theme `Length` from a YAML scalar: a bare number is pt, `Npt` is
/// absolute, `Nx` is relative to the parent, and simple arithmetic
/// constant-folds. A root-anchor atom (`text.size`, `text.lineheight`,
/// `line.width`) evaluates symbolically — `0.5 * text.size` folds to
/// an anchored length, not a number. `em` / `rem` are rich-text units
/// and are rejected here.
pub(crate) fn parse_length(value: &Value, path: &str) -> Result<Length> {
    let term = match value {
        Value::Number(_) => Term {
            v: value::as_f64(value, path)?,
            unit: Unit::Pt,
            anchor: None,
        },
        Value::String(s) => parse_term(s, path)?,
        _ => return Err(ThemeYamlError::at(path, "expected a length")),
    };
    match (term.unit, term.anchor) {
        (Unit::None | Unit::Pt, Some(a)) => Ok(Length::Anchored(a, term.v)),
        (Unit::None | Unit::Pt, None) => Ok(Length::Abs(term.v)),
        (Unit::X, None) => Ok(Length::Rel(term.v)),
        (Unit::X, Some(_)) => Err(ThemeYamlError::at(
            path,
            "a root reference cannot be relative to the parent too",
        )),
        (u, _) => Err(ThemeYamlError::at(
            path,
            format!(
                "`{}` is a rich-text unit; theme lengths are pt or x",
                u.suffix()
            ),
        )),
    }
}

/// A rich-text `LengthSpec` from a YAML scalar: `Npt`, `Nx`
/// (Relative), `Nem`, `Nrem`, with the same arithmetic grammar.
pub(crate) fn parse_length_spec(
    value: &Value,
    path: &str,
) -> Result<crate::text::rich::length::LengthSpec> {
    use crate::text::rich::length::LengthSpec;
    let term = match value {
        Value::Number(_) => Term {
            v: value::as_f64(value, path)?,
            unit: Unit::Pt,
            anchor: None,
        },
        Value::String(s) => parse_term(s, path)?,
        _ => return Err(ThemeYamlError::at(path, "expected a length")),
    };
    if term.anchor.is_some() {
        return Err(ThemeYamlError::at(
            path,
            "root references are theme lengths — rich text has em and rem instead",
        ));
    }
    Ok(match term.unit {
        Unit::None | Unit::Pt => LengthSpec::Pt(term.v),
        Unit::X => LengthSpec::Relative(term.v),
        Unit::Em => LengthSpec::Em(term.v),
        Unit::Rem => LengthSpec::Rem(term.v),
    })
}

/// A rich-text `LineHeightSpec`: a bare number is a multiplier, `Npt`
/// absolute, `Nx` relative to the parent.
pub(crate) fn parse_lineheight_spec(
    value: &Value,
    path: &str,
) -> Result<crate::text::rich::length::LineHeightSpec> {
    use crate::text::rich::length::LineHeightSpec;
    match value {
        Value::Number(_) => Ok(LineHeightSpec::Mult(value::as_f64(value, path)?)),
        Value::String(s) => {
            let term = parse_term(s, path)?;
            if term.anchor.is_some() {
                return Err(ThemeYamlError::at(
                    path,
                    "root references are theme lengths — rich text has em and rem instead",
                ));
            }
            Ok(match term.unit {
                Unit::None => LineHeightSpec::Mult(term.v),
                Unit::Pt => LineHeightSpec::Pt(term.v),
                Unit::X => LineHeightSpec::Relative(term.v),
                u => {
                    return Err(ThemeYamlError::at(
                        path,
                        format!("`{}` is not a lineheight unit", u.suffix()),
                    ))
                }
            })
        }
        _ => Err(ThemeYamlError::at(path, "expected a lineheight")),
    }
}

/// An absolute pt number from a YAML scalar — for fields that carry a
/// plain `f64` rather than a `Length`. Relative values are rejected.
pub(crate) fn parse_pt(value: &Value, path: &str) -> Result<f64> {
    match parse_length(value, path)? {
        Length::Abs(v) => Ok(v),
        Length::Rel(_) | Length::Anchored(..) => Err(ThemeYamlError::at(
            path,
            "expected an absolute pt value, not a relative or anchored one",
        )),
    }
}

// ─── Colors ────────────────────────────────────────────────────────

/// Recursive-descent parser for the color grammar: hex literals,
/// identifiers, and `mix` / `alpha` / `named` function calls.
struct ColorParser<'a> {
    s: &'a [u8],
    i: usize,
    path: &'a str,
    palette: &'a Palette,
    depth: usize,
}

impl<'a> ColorParser<'a> {
    fn new(s: &'a str, path: &'a str, palette: &'a Palette) -> Self {
        Self {
            s: s.as_bytes(),
            i: 0,
            path,
            palette,
            depth: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }

    fn eat(&mut self, b: u8) -> bool {
        self.skip_ws();
        if self.s.get(self.i) == Some(&b) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn err(&self, message: impl Into<String>) -> ThemeYamlError {
        ThemeYamlError::at(self.path, message)
    }

    fn number(&mut self) -> Result<f64> {
        self.skip_ws();
        let start = self.i;
        if self.s.get(self.i) == Some(&b'-') || self.s.get(self.i) == Some(&b'+') {
            self.i += 1;
        }
        while self.i < self.s.len() && (self.s[self.i].is_ascii_digit() || self.s[self.i] == b'.') {
            self.i += 1;
        }
        if self.i == start {
            return Err(self.err("expected a number"));
        }
        std::str::from_utf8(&self.s[start..self.i])
            .map_err(|_| self.err("invalid number"))?
            .parse()
            .map_err(|_| self.err("invalid number"))
    }

    fn ident(&mut self) -> Result<&'a str> {
        self.skip_ws();
        let start = self.i;
        while self.i < self.s.len()
            && (self.s[self.i].is_ascii_alphanumeric() || self.s[self.i] == b'_')
        {
            self.i += 1;
        }
        if self.i == start {
            return Err(self.err("expected a color name"));
        }
        std::str::from_utf8(&self.s[start..self.i]).map_err(|_| self.err("invalid name"))
    }

    fn color(&mut self) -> Result<ThemeColor> {
        self.skip_ws();
        if self.eat(b'#') {
            return self.hex();
        }
        let name = self.ident()?;
        self.skip_ws();
        if self.eat(b'(') {
            self.depth += 1;
            if self.depth > MAX_PARSE_DEPTH {
                return Err(self.err("color expression nested too deeply"));
            }
            let inner = self.call(name);
            self.depth -= 1;
            return inner;
        }
        self.bare(name)
    }

    /// A bare identifier: palette anchor, then a named palette entry
    /// the file defines, then a CSS keyword, then — deferred — a
    /// named reference the application target may define.
    fn bare(&self, name: &str) -> Result<ThemeColor> {
        match name {
            "paper" => return Ok(ThemeColor::Paper),
            "ink" => return Ok(ThemeColor::Ink),
            "accent" => return Ok(ThemeColor::Accent),
            "none" => {
                return Err(
                    self.err("`none` is only valid on fields that accept an explicit no-color")
                )
            }
            _ => {}
        }
        if self.palette.named.contains_key(name) {
            return Ok(ThemeColor::named(name));
        }
        // A CSS keyword is concrete.
        if let Some([r, g, b]) = crate::text::rich::css_color(name) {
            return Ok(ThemeColor::Fixed(crate::color::Color::from_rgba8(
                r, g, b, 255,
            )));
        }
        // Anything else parses as a named reference even though the
        // file's own palette doesn't define it — a part document may
        // legitimately reference a name only the theme it lands on
        // defines. Documents that load as themes are validated after
        // the merge.
        Ok(ThemeColor::named(name))
    }

    fn hex(&mut self) -> Result<ThemeColor> {
        let start = self.i;
        while self.i < self.s.len() && self.s[self.i].is_ascii_hexdigit() {
            self.i += 1;
        }
        let digits = std::str::from_utf8(&self.s[start..self.i])
            .map_err(|_| self.err("invalid hex color"))?;
        let byte = |pair: &str| -> Result<u8> {
            u8::from_str_radix(pair, 16).map_err(|_| self.err("invalid hex color"))
        };
        let (r, g, b, a) = match digits.len() {
            3 | 4 => {
                let nibbles: Vec<u8> = digits
                    .chars()
                    .map(|c| c.to_digit(16).unwrap() as u8 * 17)
                    .collect();
                (
                    nibbles[0],
                    nibbles[1],
                    nibbles[2],
                    *nibbles.get(3).unwrap_or(&255),
                )
            }
            6 | 8 => (
                byte(&digits[0..2])?,
                byte(&digits[2..4])?,
                byte(&digits[4..6])?,
                if digits.len() == 8 {
                    byte(&digits[6..8])?
                } else {
                    255
                },
            ),
            _ => {
                return Err(self.err(format!(
                    "hex colors take 3, 4, 6 or 8 digits, found {}",
                    digits.len()
                )))
            }
        };
        Ok(ThemeColor::Fixed(crate::color::Color::from_rgba8(
            r, g, b, a,
        )))
    }

    fn call(&mut self, name: &str) -> Result<ThemeColor> {
        let close = |p: &mut Self| -> Result<()> {
            if !p.eat(b')') {
                return Err(p.err("expected `)`"));
            }
            Ok(())
        };
        match name {
            "named" => {
                let inner = self.ident()?;
                close(self)?;
                Ok(ThemeColor::named(inner))
            }
            "mix" => {
                let a = self.color()?;
                if !self.eat(b',') {
                    return Err(self.err("mix takes `mix(a, b, t)` — expected `,`"));
                }
                let b = self.color()?;
                if !self.eat(b',') {
                    return Err(self.err("mix takes `mix(a, b, t)` — expected `,`"));
                }
                let t = self.number()?;
                if !(0.0..=1.0).contains(&t) {
                    return Err(self.err("mix fraction must be in 0..=1"));
                }
                self.skip_ws();
                let space = if self.eat(b',') {
                    let space = self.ident()?;
                    match space {
                        "srgb" => crate::color::ColorSpace::Srgb,
                        "oklab" => crate::color::ColorSpace::Oklab,
                        _ => {
                            return Err(self.err(format!(
                                "unknown color space `{space}` (expected srgb or oklab)"
                            )))
                        }
                    }
                } else {
                    crate::color::ColorSpace::Srgb
                };
                close(self)?;
                Ok(ThemeColor::Mix(Box::new(a), Box::new(b), t, space))
            }
            "alpha" => {
                let inner = self.color()?;
                if !self.eat(b',') {
                    return Err(self.err("alpha takes `alpha(color, a)` — expected `,`"));
                }
                let a = self.number()?;
                if !(0.0..=1.0).contains(&a) {
                    return Err(self.err("alpha must be in 0..=1"));
                }
                close(self)?;
                Ok(ThemeColor::alpha(inner, a as f32))
            }
            _ => Err(self.err(format!(
                "unknown color function `{name}` (expected mix, alpha or named)"
            ))),
        }
    }

    fn finish(mut self) -> Result<ThemeColor> {
        let c = self.color()?;
        self.skip_ws();
        if self.i != self.s.len() {
            return Err(self.err(format!(
                "unexpected trailing input `{}`",
                String::from_utf8_lossy(&self.s[self.i..])
            )));
        }
        Ok(c)
    }
}

/// A `ThemeColor` from a YAML string: hex, a palette anchor, a named
/// palette entry, a CSS keyword, or a `mix` / `alpha` / `named` call.
pub(crate) fn parse_color(value: &Value, palette: &Palette, path: &str) -> Result<ThemeColor> {
    let s = as_str(value, path)?;
    ColorParser::new(s, path, palette).finish()
}

/// The tri-state an `Option<ThemeColor>` field accepts: key absent
/// (handled by the caller), `none` — an explicit no-color — or a
/// color.
pub(crate) fn parse_color_or_none(
    value: &Value,
    palette: &Palette,
    path: &str,
) -> Result<Option<ThemeColor>> {
    let s = as_str(value, path)?;
    if s == "none" {
        return Ok(None);
    }
    ColorParser::new(s, path, palette).finish().map(Some)
}

/// A concrete `Color` — for the palette anchors, which are not
/// palette-relative. Hex or a CSS keyword.
pub(crate) fn parse_concrete_color(value: &Value, path: &str) -> Result<crate::color::Color> {
    let s = as_str(value, path)?;
    if let Some([r, g, b]) = crate::text::rich::css_color(s) {
        return Ok(crate::color::Color::from_rgba8(r, g, b, 255));
    }
    // Reuse the full parser with an empty palette: anything that
    // survives to `Fixed` is concrete; anchors / named / mixes are not.
    let palette = Palette {
        paper: crate::color::Color::BLACK,
        ink: crate::color::Color::BLACK,
        accent: crate::color::Color::BLACK,
        named: Default::default(),
    };
    match ColorParser::new(s, path, &palette).finish() {
        Ok(ThemeColor::Fixed(c)) => Ok(c),
        Ok(_) => Err(ThemeYamlError::at(
            path,
            "a palette anchor must be a concrete color (hex or a CSS keyword)",
        )),
        Err(e) => Err(e),
    }
}

// ─── Margins ───────────────────────────────────────────────────────

/// One margin side: `inherit` stays unset, anything else is a length.
fn side<T>(
    value: &Value,
    path: &str,
    one: impl Fn(&Value, &str) -> Result<T>,
) -> Result<Option<T>> {
    if let Value::String(s) = value {
        if s == "inherit" {
            return Ok(None);
        }
    }
    one(value, path).map(Some)
}

/// CSS margin shorthand into `[top, right, bottom, left]` sparse
/// slots: a scalar (all sides), a 1–4 entry sequence, or a map with
/// `top` / `right` / `bottom` / `left` and an `any` default.
fn parse_sides<T: Copy>(
    value: &Value,
    path: &str,
    one: impl Fn(&Value, &str) -> Result<T>,
) -> Result<[Option<T>; 4]> {
    match value {
        Value::Mapping(m) => {
            let mut out = [None; 4];
            let mut any = None;
            for (k, v) in m {
                let key = k
                    .as_str()
                    .ok_or_else(|| ThemeYamlError::at(path, "non-string side key"))?;
                if matches!(v, Value::Null) {
                    return Err(ThemeYamlError::at(
                        format!("{path}.{key}"),
                        "null is not meaningful here — omit the key instead",
                    ));
                }
                let slot = match key {
                    "top" => Some(0),
                    "right" => Some(1),
                    "bottom" => Some(2),
                    "left" => Some(3),
                    "any" => None,
                    _ => {
                        return Err(ThemeYamlError::at(
                            format!("{path}.{key}"),
                            format!(
                                "unknown side `{key}` (expected top, right, bottom, left or any)"
                            ),
                        ))
                    }
                };
                let parsed = side(v, &format!("{path}.{key}"), &one)?;
                match slot {
                    Some(i) => out[i] = parsed,
                    None => any = parsed,
                }
            }
            if any.is_some() {
                for s in out.iter_mut() {
                    if s.is_none() {
                        *s = any;
                    }
                }
            }
            Ok(out)
        }
        Value::Sequence(seq) => {
            if seq.is_empty() || seq.len() > 4 {
                return Err(ThemeYamlError::at(
                    path,
                    "a margin shorthand takes 1 to 4 entries",
                ));
            }
            let mut entries = Vec::with_capacity(seq.len());
            for (i, v) in seq.iter().enumerate() {
                entries.push(side(v, &format!("{path}[{i}]"), &one)?);
            }
            let [t, r, b, l] = match entries.as_slice() {
                [a] => [*a, *a, *a, *a],
                [v, h] => [*v, *h, *v, *h],
                [t, h, b] => [*t, *h, *b, *h],
                [t, r, b, l] => [*t, *r, *b, *l],
                _ => unreachable!(),
            };
            Ok([t, r, b, l])
        }
        Value::Null => Err(ThemeYamlError::at(
            path,
            "null is not meaningful here — omit the key instead",
        )),
        scalar => {
            let v = side(scalar, path, &one)?;
            Ok([v, v, v, v])
        }
    }
}

/// A sparse margin from a YAML scalar / sequence / map.
pub(crate) fn parse_margin_part(value: &Value, path: &str) -> Result<MarginPart> {
    let [top, right, bottom, left] = parse_sides(value, path, parse_length)?;
    Ok(MarginPart {
        top,
        right,
        bottom,
        left,
    })
}

/// A sparse rich-text margin (over `LengthSpec`s) from the same
/// shorthand.
pub(crate) fn parse_rich_sides(
    value: &Value,
    path: &str,
) -> Result<[Option<crate::text::rich::length::LengthSpec>; 4]> {
    parse_sides(value, path, parse_length_spec)
}

// ─── Fonts ─────────────────────────────────────────────────────────

/// A font weight: 1..=1000, or a CSS weight name.
pub(crate) fn parse_weight(value: &Value, path: &str) -> Result<u16> {
    match value {
        Value::Number(_) => {
            let w = as_f64(value, path)?;
            if !(1.0..=1000.0).contains(&w) || w.fract() != 0.0 {
                return Err(ThemeYamlError::at(
                    path,
                    "weight must be an integer in 1..=1000",
                ));
            }
            Ok(w as u16)
        }
        Value::String(s) => match s.as_str() {
            "thin" | "hairline" => Ok(100),
            "extra_light" | "extra-light" | "ultra_light" | "ultra-light" => Ok(200),
            "light" => Ok(300),
            "regular" | "normal" => Ok(400),
            "medium" => Ok(500),
            "semibold" | "semi_bold" | "semi-bold" | "demi_bold" | "demi-bold" => Ok(600),
            "bold" => Ok(700),
            "extra_bold" | "extra-bold" | "ultra_bold" | "ultra-bold" => Ok(800),
            "black" | "heavy" => Ok(900),
            _ => Err(ThemeYamlError::at(path, format!("unknown weight `{s}`"))),
        },
        _ => Err(ThemeYamlError::at(path, "expected a font weight")),
    }
}

/// A `FontWidth` from a name or a CSS `font-stretch` percentage.
fn parse_font_width(value: &Value, path: &str) -> Result<FontWidth> {
    match value {
        Value::Number(_) => {
            let pct = as_f64(value, path)?;
            let by_pct = [
                (50.0, FontWidth::UltraCondensed),
                (62.5, FontWidth::ExtraCondensed),
                (75.0, FontWidth::Condensed),
                (87.5, FontWidth::SemiCondensed),
                (100.0, FontWidth::Normal),
                (112.5, FontWidth::SemiExpanded),
                (125.0, FontWidth::Expanded),
                (150.0, FontWidth::ExtraExpanded),
                (200.0, FontWidth::UltraExpanded),
            ];
            by_pct
                .iter()
                .find(|(p, _)| *p == pct)
                .map(|(_, w)| *w)
                .ok_or_else(|| {
                    ThemeYamlError::at(
                        path,
                        "width must be one of the CSS font-stretch percentages \
                         (50, 62.5, 75, 87.5, 100, 112.5, 125, 150, 200)",
                    )
                })
        }
        Value::String(s) => match s.as_str() {
            "ultra_condensed" | "ultra-condensed" => Ok(FontWidth::UltraCondensed),
            "extra_condensed" | "extra-condensed" => Ok(FontWidth::ExtraCondensed),
            "condensed" => Ok(FontWidth::Condensed),
            "semi_condensed" | "semi-condensed" => Ok(FontWidth::SemiCondensed),
            "normal" => Ok(FontWidth::Normal),
            "semi_expanded" | "semi-expanded" => Ok(FontWidth::SemiExpanded),
            "expanded" => Ok(FontWidth::Expanded),
            "extra_expanded" | "extra-expanded" => Ok(FontWidth::ExtraExpanded),
            "ultra_expanded" | "ultra-expanded" => Ok(FontWidth::UltraExpanded),
            _ => Err(ThemeYamlError::at(path, format!("unknown width `{s}`"))),
        },
        _ => Err(ThemeYamlError::at(path, "expected a font width")),
    }
}

/// A family list entry: a generic keyword or a named family.
fn family_entry(name: &str) -> Option<FontFamily> {
    match name.to_ascii_lowercase().as_str() {
        "serif" => Some(FontFamily::Serif),
        "sans-serif" | "sans" => Some(FontFamily::SansSerif),
        "monospace" | "mono" => Some(FontFamily::Mono),
        "cursive" => Some(FontFamily::Cursive),
        "fantasy" => Some(FontFamily::Fantasy),
        "system-ui" | "system_ui" => Some(FontFamily::SystemUi),
        _ => None,
    }
}

/// A `FontFamily` from a comma-separated string or a list of strings.
fn parse_family(value: &Value, path: &str) -> Result<FontFamily> {
    let names: Vec<String> = match value {
        Value::String(s) => s.split(',').map(|p| p.trim().to_string()).collect(),
        Value::Sequence(seq) => {
            let mut out = Vec::with_capacity(seq.len());
            for (i, v) in seq.iter().enumerate() {
                out.push(as_str(v, &format!("{path}[{i}]"))?.to_string());
            }
            out
        }
        _ => return Err(ThemeYamlError::at(path, "expected a font family")),
    };
    if names.len() == 1 {
        if let Some(generic) = family_entry(&names[0]) {
            return Ok(generic);
        }
    }
    if names.iter().all(|n| family_entry(n).is_none()) {
        return Ok(FontFamily::Named(names));
    }
    // A chain mixing named families and generic categories.
    let entries = names
        .iter()
        .map(|n| match family_entry(n) {
            Some(generic) => crate::style_vocab::FontFamilyEntry::Generic(generic_kind(generic)),
            None => crate::style_vocab::FontFamilyEntry::Named(n.clone()),
        })
        .collect();
    Ok(FontFamily::Chain(entries))
}

/// The [`GenericFamilyKind`] matching a generic [`FontFamily`] variant.
fn generic_kind(generic: FontFamily) -> crate::style_vocab::GenericFamilyKind {
    use crate::style_vocab::GenericFamilyKind;
    match generic {
        FontFamily::Serif => GenericFamilyKind::Serif,
        FontFamily::SansSerif => GenericFamilyKind::SansSerif,
        FontFamily::Mono => GenericFamilyKind::Mono,
        FontFamily::Cursive => GenericFamilyKind::Cursive,
        FontFamily::Fantasy => GenericFamilyKind::Fantasy,
        FontFamily::SystemUi => GenericFamilyKind::SystemUi,
        _ => unreachable!("family_entry only yields generic variants"),
    }
}

/// A 4-byte OpenType tag.
fn tag4(name: &str, path: &str) -> Result<[u8; 4]> {
    let b = name.as_bytes();
    if b.len() != 4 {
        return Err(ThemeYamlError::at(
            path,
            format!("OpenType tag `{name}` must be exactly 4 characters"),
        ));
    }
    Ok([b[0], b[1], b[2], b[3]])
}

/// A theme `FontSpec` from a YAML map, plus the sub-fields `null`
/// cleared (applied after the spec cascades over the parent's).
/// `features` / `variations` are per-tag-merging lists, so they take
/// no reset spelling.
pub(crate) fn parse_font_spec(map: &mut Map, path: &str) -> Result<(FontSpec, Vec<&'static str>)> {
    let mut spec = FontSpec::default();
    let mut resets = Vec::new();
    match map.take_resettable("family")? {
        Taken::Absent => {}
        Taken::Reset => resets.push("family"),
        Taken::Value(v) => spec.family = Some(parse_family(v, &format!("{path}.family"))?),
    }
    match map.take_resettable("weight")? {
        Taken::Absent => {}
        Taken::Reset => resets.push("weight"),
        Taken::Value(v) => {
            spec.weight = Some(FontWeight(parse_weight(v, &format!("{path}.weight"))?))
        }
    }
    match map.take_resettable("width")? {
        Taken::Absent => {}
        Taken::Reset => resets.push("width"),
        Taken::Value(v) => spec.width = Some(parse_font_width(v, &format!("{path}.width"))?),
    }
    match map.take_resettable("style")? {
        Taken::Absent => {}
        Taken::Reset => resets.push("style"),
        Taken::Value(v) => {
            spec.style = Some(parse_font_style(v, &format!("{path}.style"))?);
        }
    }
    if let Some(v) = map.take("features")? {
        let p = format!("{path}.features");
        let Value::Mapping(entries) = v else {
            return Err(ThemeYamlError::at(&p, "expected a map"));
        };
        let mut features = Vec::with_capacity(entries.len());
        for (k, fv) in entries {
            let name = k
                .as_str()
                .ok_or_else(|| ThemeYamlError::at(&p, "non-string feature tag"))?;
            let value = match fv {
                Value::Bool(b) => u32::from(*b),
                Value::Number(_) => {
                    let v = value::as_f64(fv, &format!("{p}.{name}"))?;
                    if v.fract() != 0.0 || v < 0.0 || v > u32::MAX as f64 {
                        return Err(ThemeYamlError::at(
                            format!("{p}.{name}"),
                            "feature values are integers in 0..=4294967295",
                        ));
                    }
                    v as u32
                }
                _ => {
                    return Err(ThemeYamlError::at(
                        format!("{p}.{name}"),
                        "expected true, false or a number",
                    ))
                }
            };
            features.push(crate::plot::theme::FontFeature::new(tag4(name, &p)?, value));
        }
        spec.features = features;
    }
    if let Some(v) = map.take("variations")? {
        let p = format!("{path}.variations");
        let Value::Mapping(entries) = v else {
            return Err(ThemeYamlError::at(&p, "expected a map"));
        };
        let mut variations = Vec::with_capacity(entries.len());
        for (k, vv) in entries {
            let name = k
                .as_str()
                .ok_or_else(|| ThemeYamlError::at(&p, "non-string variation tag"))?;
            let value = as_f64(vv, &format!("{p}.{name}"))? as f32;
            variations.push(crate::plot::theme::FontVariation::new(
                tag4(name, &p)?,
                value,
            ));
        }
        spec.variations = variations;
    }
    map.finish()?;
    Ok((spec, resets))
}

/// A `FontStyle`: a name, or `{ oblique: <degrees> }`.
fn parse_font_style(value: &Value, path: &str) -> Result<FontStyle> {
    match value {
        Value::String(s) => match s.as_str() {
            "normal" => Ok(FontStyle::Normal),
            "italic" => Ok(FontStyle::Italic),
            "oblique" => Ok(FontStyle::Oblique(14.0)),
            _ => Err(ThemeYamlError::at(path, format!("unknown style `{s}`"))),
        },
        Value::Mapping(_) => {
            let mut m = Map::track(path, value)?;
            let angle = m
                .take("oblique")?
                .ok_or_else(|| ThemeYamlError::at(path, "expected an `oblique` key"))?;
            let deg = parse_angle_degrees(angle, path)?;
            m.finish()?;
            Ok(FontStyle::Oblique(deg as f32))
        }
        _ => Err(ThemeYamlError::at(path, "expected a font style")),
    }
}

// ─── Linetype ──────────────────────────────────────────────────────

/// A dash pattern: a named pattern (`solid`, `dashed`, `dotted`,
/// `dashdot`), or an inline step list — plain lengths alternating
/// dash / gap, or `{ dash: … }` / `{ gap: … }` / `{ dot: … }` /
/// `{ marker: name }` step maps.
pub(crate) fn parse_linetype(value: &Value, path: &str) -> Result<Arc<[LinetypeStep]>> {
    match value {
        Value::String(s) => match s.as_str() {
            "solid" => Ok(crate::linetype::solid()),
            "dashed" => Ok(crate::linetype::dashed()),
            "dotted" => Ok(crate::linetype::dotted()),
            "dashdot" => Ok(crate::linetype::dashdot()),
            _ => Err(ThemeYamlError::at(
                path,
                format!(
                    "unknown linetype `{s}` (expected solid, dashed, dotted, dashdot, or a step list)"
                ),
            )),
        },
        Value::Sequence(seq) => {
            let mut steps = Vec::with_capacity(seq.len());
            // Plain lengths alternate dash / gap, starting with a dash.
            let mut want_dash = true;
            for (i, v) in seq.iter().enumerate() {
                let p = format!("{path}[{i}]");
                match v {
                    Value::Mapping(_) => {
                        let mut m = Map::track(&p, v)?;
                        if let Some(d) = m.take("dash")? {
                            steps.push(LinetypeStep::Dash(parse_pt(d, &format!("{p}.dash"))?));
                        } else if let Some(d) = m.take("dot")? {
                            steps.push(LinetypeStep::Dash(parse_pt(d, &format!("{p}.dot"))?));
                        } else if let Some(g) = m.take("gap")? {
                            steps.push(LinetypeStep::Gap(parse_pt(g, &format!("{p}.gap"))?));
                        } else if let Some(name) = m.take_str("marker")? {
                            steps.push(LinetypeStep::Marker(Arc::from(name)));
                        } else {
                            return Err(ThemeYamlError::at(
                                &p,
                                "expected a dash, dot, gap or marker step",
                            ));
                        }
                        m.finish()?;
                    }
                    _ => {
                        let v = parse_pt(v, &p)?;
                        steps.push(if want_dash {
                            LinetypeStep::Dash(v)
                        } else {
                            LinetypeStep::Gap(v)
                        });
                        want_dash = !want_dash;
                    }
                }
            }
            Ok(Arc::from(steps))
        }
        _ => Err(ThemeYamlError::at(path, "expected a linetype")),
    }
}

// ─── Small enums ───────────────────────────────────────────────────

/// `value` as one of `choices`, or an error naming them.
fn one_of<T>(value: &Value, path: &str, choices: &[(&str, T)]) -> Result<T>
where
    T: Copy,
{
    let s = as_str(value, path)?;
    choices
        .iter()
        .find(|(name, _)| *name == s)
        .map(|(_, v)| *v)
        .ok_or_else(|| {
            let names: Vec<&str> = choices.iter().map(|(n, _)| *n).collect();
            ThemeYamlError::at(
                path,
                format!("unknown value `{s}` (expected {})", names.join(", ")),
            )
        })
}

/// `start | center | end | justify`.
pub(crate) fn parse_halign(value: &Value, path: &str) -> Result<HAlign> {
    one_of(
        value,
        path,
        &[
            ("start", HAlign::Start),
            ("center", HAlign::Center),
            ("end", HAlign::End),
            ("justify", HAlign::Justify),
        ],
    )
}

/// `top | middle | baseline | bottom`.
pub(crate) fn parse_valign(value: &Value, path: &str) -> Result<VAlign> {
    one_of(
        value,
        path,
        &[
            ("top", VAlign::Top),
            ("middle", VAlign::Middle),
            ("baseline", VAlign::Baseline),
            ("bottom", VAlign::Bottom),
        ],
    )
}

/// An angle in degrees: a bare number (degrees), or a string with a
/// `deg`, `rad` or `pi` suffix — `45deg`, `0.5rad`, `1.5pi` (= 270°).
pub(crate) fn parse_angle_degrees(value: &Value, path: &str) -> Result<f64> {
    let expected = "expected an angle like `10deg`, `0.5rad` or `1.5pi`";
    match value {
        Value::Number(_) => as_f64(value, path),
        Value::String(s) => {
            let s = s.trim();
            for (suffix, scale) in [
                ("deg", 1.0),
                ("rad", 180.0 / std::f64::consts::PI),
                ("pi", 180.0),
            ] {
                if let Some(n) = s.strip_suffix(suffix) {
                    let v: f64 = n
                        .trim()
                        .parse()
                        .map_err(|_| ThemeYamlError::at(path, expected))?;
                    let v = v * scale;
                    if !v.is_finite() {
                        return Err(ThemeYamlError::at(path, "angle is not finite"));
                    }
                    return Ok(v);
                }
            }
            Err(ThemeYamlError::at(path, expected))
        }
        _ => Err(ThemeYamlError::at(path, expected)),
    }
}

/// `along | across` or an angle (see [`parse_angle_degrees`]).
pub(crate) fn parse_rotation(value: &Value, path: &str) -> Result<Rotation> {
    match value {
        Value::String(s) if s == "along" => Ok(Rotation::Along),
        Value::String(s) if s == "across" => Ok(Rotation::Across),
        _ => Ok(Rotation::Degrees(parse_angle_degrees(value, path)? as f32)),
    }
}

/// `butt | round | square`.
pub(crate) fn parse_cap(value: &Value, path: &str) -> Result<Cap> {
    one_of(
        value,
        path,
        &[
            ("butt", Cap::Butt),
            ("round", Cap::Round),
            ("square", Cap::Square),
        ],
    )
}

/// `miter | round | bevel`.
pub(crate) fn parse_join(value: &Value, path: &str) -> Result<Join> {
    one_of(
        value,
        path,
        &[
            ("miter", Join::Miter),
            ("round", Join::Round),
            ("bevel", Join::Bevel),
        ],
    )
}

/// `single | double`.
pub(crate) fn parse_line_style(value: &Value, path: &str) -> Result<LineStyle> {
    one_of(
        value,
        path,
        &[("single", LineStyle::Single), ("double", LineStyle::Double)],
    )
}

/// `outside | inside`.
pub(crate) fn parse_title_location(value: &Value, path: &str) -> Result<TitleLocation> {
    one_of(
        value,
        path,
        &[
            ("outside", TitleLocation::Outside),
            ("inside", TitleLocation::Inside),
        ],
    )
}

/// `auto | horizontal | vertical`.
/// `panel | edge`.
pub(crate) fn parse_align_to(value: &Value, path: &str) -> Result<crate::plot::theme::AlignTo> {
    one_of(
        value,
        path,
        &[
            ("panel", crate::plot::theme::AlignTo::Panel),
            ("edge", crate::plot::theme::AlignTo::Edge),
        ],
    )
}

/// `stretch | cover | contain`.
pub(crate) fn parse_fit(value: &Value, path: &str) -> Result<crate::plot::geom::ImageFit> {
    one_of(
        value,
        path,
        &[
            ("stretch", crate::plot::geom::ImageFit::Stretch),
            ("cover", crate::plot::geom::ImageFit::Cover),
            ("contain", crate::plot::geom::ImageFit::Contain),
        ],
    )
}

/// `nearest | bilinear`.
pub(crate) fn parse_sampling(value: &Value, path: &str) -> Result<crate::brush::Sampling> {
    one_of(
        value,
        path,
        &[
            ("nearest", crate::brush::Sampling::Nearest),
            ("bilinear", crate::brush::Sampling::Bilinear),
        ],
    )
}

/// A boolean scalar.
pub(crate) fn parse_bool(value: &Value, path: &str) -> Result<bool> {
    as_bool(value, path)
}
