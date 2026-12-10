//! YAML theme loader — parses a hand-authorable theme file per
//! `docs/theme-yaml.md`.
//!
//! Every document parses to a sparse [`ThemePart`] first — omission
//! means "no opinion", `blank` hides a slot (or a whole subtree),
//! `field: null` clears a field. What the loader returns depends on
//! the document's `complete` key and what its `extends` points at:
//!
//! - `complete: true` — a [`Theme`]: the part merged over
//!   [`Theme::null`] (no `extends`), or over the extended theme.
//! - `extends` a built-in variant or a complete file — a [`Theme`]:
//!   the part merged over it.
//! - otherwise — a [`ThemePart`]. `extends` may still name another
//!   *part* file, which composes underneath (part over part).
//!
//! A part applies onto any theme with [`Theme::merge`] — per plot
//! through `Plot::theme_override`, per composition through
//! `PlotComposition::set_theme_override_at`. [`load_theme`] and
//! [`load_theme_part`] project the result one way each and error on
//! the other kind, pointing at the right loader.
//!
//! Colors referencing named palette entries the file doesn't define
//! pass through at parse time — a part may legitimately name a color
//! only the application target defines. Documents that load as themes
//! are validated after the merge: an unknown name or a reference
//! cycle is a load error there.
//!
//! The YAML parsing is `serde_yaml`'s; the color / length / margin /
//! linetype micro-grammars are hand-written in [`scalar`].

mod element;
mod error;
mod export;
mod registry;
mod rich;
mod scalar;
mod table;
mod value;

use std::path::{Path, PathBuf};

use serde_yaml::Value;

pub use error::ThemeYamlError;
pub use export::{export_theme, export_theme_diff, export_theme_part};
pub use registry::ThemeRegistry;

use element::Sparse;
use error::Result;
use value::Map;

use super::element::LineElementPart;
use super::plot::PlotThemePart;
use super::table::TableThemePart;
use super::{
    AxisThemePart, Element, GeomThemePart, LegendThemePart, Length, Palette, PalettePart,
    PerAxisPart, PerChannel, Sided, Theme, ThemeColor, ThemePart,
};

/// The `api_version` value this build reads. Optional in a document —
/// the loader enforces it when present and errors on anything else,
/// so a format change fails with a clear message rather than a later
/// unknown-key error. The exporter always emits it.
pub const API_VERSION: &str = "hep/v1";

/// Validate an `api_version` header against the format this build
/// reads: `hep/vMAJOR[.MINOR]`, rejecting a different major or a
/// newer minor — the up-front error that keeps a too-new file from
/// surfacing as a cascade of unknown-key errors.
fn check_api_version(s: &str) -> Result<()> {
    let parsed = s.strip_prefix("hep/v").and_then(|rest| {
        let (major, minor) = rest.split_once('.').unwrap_or((rest, "0"));
        let major: u32 = major.parse().ok()?;
        let minor: u32 = minor.parse().ok()?;
        Some((major, minor))
    });
    if parsed != Some((1, 0)) {
        return Err(ThemeYamlError::at(
            "api_version",
            format!("unsupported api_version `{s}` — this build reads `{API_VERSION}`"),
        ));
    }
    Ok(())
}

/// Metadata a theme document may carry about itself (`name`,
/// `description`, `version`). Inert: parsed and handed back to the
/// caller, never consulted during loading — nothing in the document
/// or the theme resolves against it. A GUI theme editor reads it for
/// display names; the exporter does not emit it, since a `Theme`
/// does not carry it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ThemeYamlMeta {
    /// The document's display name, if it carries one.
    pub name: Option<String>,
    /// A free-text description.
    pub description: Option<String>,
    /// A version tag — string or number in the file, held as a string.
    pub version: Option<String>,
}

/// What a theme document loads as: a complete theme, or a sparse
/// override part. See the module docs for the kind rules.
/// `Theme` is large (the whole tree), so the enum is large — the
/// loader's recursion moves the boxed `Inner` instead; this shape
/// materializes once at the boundary.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum LoadedTheme {
    /// A complete theme — the document's part merged over its base.
    Theme(Theme),
    /// A sparse override part, ready for `Theme::merge` /
    /// `Plot::theme_override`.
    Part(ThemePart),
}

/// The boxed shape the recursive loader moves: a `LoadedTheme` is
/// tens of KB, and by-value frames that size multiply through an
/// `extends` chain's recursion. Everything internal moves boxed; the
/// public enum materializes once at the boundary.
enum Inner {
    /// A complete theme, boxed.
    Theme(Box<Theme>),
    /// A sparse override part, boxed.
    Part(Box<ThemePart>),
}

impl Inner {
    /// Materialize the public loaded form.
    fn into_loaded(self) -> LoadedTheme {
        match self {
            Inner::Theme(theme) => LoadedTheme::Theme(*theme),
            Inner::Part(part) => LoadedTheme::Part(*part),
        }
    }
}

/// The source of a theme an `extends: "@name"` reference resolved
/// to: the document text plus the directory its own path-relative
/// `extends` resolve against (`None` inherits the extending
/// document's directory, the right default for sources with no
/// filesystem home).
#[derive(Debug, Clone, PartialEq)]
pub struct ThemeSource {
    /// The referenced document's text.
    pub source: String,
    /// The directory its own path-relative `extends` resolve against.
    pub dir: Option<PathBuf>,
}

impl ThemeSource {
    /// A source with an explicit base directory.
    pub fn new(source: impl Into<String>, dir: impl Into<PathBuf>) -> Self {
        Self {
            source: source.into(),
            dir: Some(dir.into()),
        }
    }
}

impl From<String> for ThemeSource {
    /// A source with no base directory of its own.
    fn from(source: String) -> Self {
        Self { source, dir: None }
    }
}

impl From<&str> for ThemeSource {
    /// A source with no base directory of its own.
    fn from(source: &str) -> Self {
        Self {
            source: source.to_string(),
            dir: None,
        }
    }
}

/// A host registry resolver: maps the name of an `extends: "@name"`
/// reference to that theme's [`ThemeSource`], or `None` when the
/// registry doesn't hold it.
type Resolver<'a> = &'a dyn Fn(&str) -> Option<ThemeSource>;

// ─── Entry points ────────────────────────────────────────────────────────────

/// Parse a theme YAML document into a [`Theme`]. The document must be
/// theme-kind — `complete: true`, or `extends` naming a built-in
/// variant or another theme; a theme *part* document is a load error
/// here (use [`load_theme_part`]). `extends:` file paths resolve
/// relative to the current working directory — use
/// [`load_theme_file`] when the source lives on disk.
///
/// Loaders follow `extends:` to any readable path, so they are for
/// documents the caller trusts; a host serving untrusted themes
/// should resolve them through [`load_theme_with_resolver`] and keep
/// its documents on `@name` references.
pub fn load_theme(source: &str) -> std::result::Result<Theme, ThemeYamlError> {
    load_source(source, None).and_then(|(loaded, _)| expect_theme(loaded))
}

/// [`load_theme`], also returning the document's [`ThemeYamlMeta`].
pub fn load_theme_with_meta(
    source: &str,
) -> std::result::Result<(Theme, ThemeYamlMeta), ThemeYamlError> {
    load_source(source, None).and_then(|(loaded, meta)| expect_theme(loaded).map(|t| (t, meta)))
}

/// [`load_theme`] with a host registry: `extends: "@name"` resolves
/// through `resolver`, which returns the named document's
/// [`ThemeSource`]. A registry document may itself extend built-ins,
/// paths (resolved against the source's own base directory) or
/// further `@name`s; a cycle through names is a load error.
pub fn load_theme_with_resolver(
    source: &str,
    resolver: impl Fn(&str) -> Option<ThemeSource>,
) -> std::result::Result<Theme, ThemeYamlError> {
    load_source(source, Some(&resolver)).and_then(|(loaded, _)| expect_theme(loaded))
}

/// Read and parse a theme YAML file into a [`Theme`], exactly as
/// [`load_theme`]. `extends:` paths resolve relative to the file's
/// own directory, recursively; a cycle is a load error.
pub fn load_theme_file(path: impl AsRef<Path>) -> std::result::Result<Theme, ThemeYamlError> {
    load_file_full(path.as_ref(), None).and_then(|(loaded, _)| expect_theme(loaded))
}

/// [`load_theme_file`], also returning the document's
/// [`ThemeYamlMeta`].
pub fn load_theme_file_with_meta(
    path: impl AsRef<Path>,
) -> std::result::Result<(Theme, ThemeYamlMeta), ThemeYamlError> {
    load_file_full(path.as_ref(), None)
        .and_then(|(loaded, meta)| expect_theme(loaded).map(|t| (t, meta)))
}

/// [`load_theme_file`] with a host registry for `extends: "@name"`,
/// exactly as [`load_theme_with_resolver`].
pub fn load_theme_file_with_resolver(
    path: impl AsRef<Path>,
    resolver: impl Fn(&str) -> Option<ThemeSource>,
) -> std::result::Result<Theme, ThemeYamlError> {
    load_file_full(path.as_ref(), Some(&resolver)).and_then(|(loaded, _)| expect_theme(loaded))
}

/// Parse a theme YAML document into a sparse [`ThemePart`] override,
/// ready for `Theme::merge` or `Plot::theme_override`. The document
/// must be part-kind — no `complete: true`, and `extends` (if any)
/// naming another part; a theme document is a load error here (use
/// [`load_theme`]).
pub fn load_theme_part(source: &str) -> std::result::Result<ThemePart, ThemeYamlError> {
    load_source(source, None).and_then(|(loaded, _)| expect_part(loaded))
}

/// [`load_theme_part`], also returning the document's
/// [`ThemeYamlMeta`].
pub fn load_theme_part_with_meta(
    source: &str,
) -> std::result::Result<(ThemePart, ThemeYamlMeta), ThemeYamlError> {
    load_source(source, None).and_then(|(loaded, meta)| expect_part(loaded).map(|p| (p, meta)))
}

/// [`load_theme_part`] with a host registry, exactly as
/// [`load_theme_with_resolver`]. The registry's part documents are
/// valid `extends` targets here.
pub fn load_theme_part_with_resolver(
    source: &str,
    resolver: impl Fn(&str) -> Option<ThemeSource>,
) -> std::result::Result<ThemePart, ThemeYamlError> {
    load_source(source, Some(&resolver)).and_then(|(loaded, _)| expect_part(loaded))
}

/// Read and parse a theme part YAML file, exactly as
/// [`load_theme_part`]. `extends:` paths resolve relative to the
/// file's own directory.
pub fn load_theme_part_file(
    path: impl AsRef<Path>,
) -> std::result::Result<ThemePart, ThemeYamlError> {
    load_file_full(path.as_ref(), None).and_then(|(loaded, _)| expect_part(loaded))
}

/// [`load_theme_part_file`], also returning the document's
/// [`ThemeYamlMeta`].
pub fn load_theme_part_file_with_meta(
    path: impl AsRef<Path>,
) -> std::result::Result<(ThemePart, ThemeYamlMeta), ThemeYamlError> {
    load_file_full(path.as_ref(), None)
        .and_then(|(loaded, meta)| expect_part(loaded).map(|p| (p, meta)))
}

/// [`load_theme_part_file`] with a host registry for
/// `extends: "@name"`, exactly as [`load_theme_part_with_resolver`].
pub fn load_theme_part_file_with_resolver(
    path: impl AsRef<Path>,
    resolver: impl Fn(&str) -> Option<ThemeSource>,
) -> std::result::Result<ThemePart, ThemeYamlError> {
    load_file_full(path.as_ref(), Some(&resolver)).and_then(|(loaded, _)| expect_part(loaded))
}

/// Project a loaded document to a theme, or explain the mismatch.
fn expect_theme(loaded: LoadedTheme) -> std::result::Result<Theme, ThemeYamlError> {
    match loaded {
        LoadedTheme::Theme(theme) => Ok(theme),
        LoadedTheme::Part(_) => Err(ThemeYamlError::at(
            "",
            "this document is a theme part (no `complete: true`, and no theme behind \
             `extends`) — load it with load_theme_part and apply it with Theme::merge \
             or Plot::theme_override",
        )),
    }
}

/// Project a loaded document to a part, or explain the mismatch.
fn expect_part(loaded: LoadedTheme) -> std::result::Result<ThemePart, ThemeYamlError> {
    match loaded {
        LoadedTheme::Part(part) => Ok(part),
        LoadedTheme::Theme(_) => Err(ThemeYamlError::at(
            "",
            "this document is a complete theme (`complete: true`, or a theme behind \
             `extends`) — load it with load_theme",
        )),
    }
}

/// Parse a document, collecting the outermost document's metadata.
fn load_source(
    source: &str,
    resolver: Option<Resolver>,
) -> std::result::Result<(LoadedTheme, ThemeYamlMeta), ThemeYamlError> {
    let root: Value =
        serde_yaml::from_str(source).map_err(|e| ThemeYamlError::at("", e.to_string()))?;
    let mut stack = Vec::new();
    let mut names = Vec::new();
    let mut meta = ThemeYamlMeta::default();
    let loaded = load_value(
        &root,
        Path::new("."),
        &mut stack,
        &mut names,
        resolver,
        Some(&mut meta),
    )?
    .into_loaded();
    Ok((loaded, meta))
}

/// Read, canonicalize and load one file, collecting its metadata.
fn load_file_full(
    path: &Path,
    resolver: Option<Resolver>,
) -> std::result::Result<(LoadedTheme, ThemeYamlMeta), ThemeYamlError> {
    let canonical = std::fs::canonicalize(path)
        .map_err(|e| ThemeYamlError::at("", format!("cannot read {}: {e}", path.display())))?;
    let mut stack = Vec::new();
    let mut names = Vec::new();
    let mut meta = ThemeYamlMeta::default();
    let loaded = load_file(
        &canonical,
        &mut stack,
        &mut names,
        resolver,
        Some(&mut meta),
    )?
    .into_loaded();
    Ok((loaded, meta))
}

/// Load one canonical file, guarding against `extends` cycles.
fn load_file(
    path: &Path,
    stack: &mut Vec<PathBuf>,
    names: &mut Vec<String>,
    resolver: Option<Resolver>,
    meta: Option<&mut ThemeYamlMeta>,
) -> Result<Inner> {
    if stack.iter().any(|p| p == path) {
        let mut chain: Vec<String> = stack.iter().map(|p| p.display().to_string()).collect();
        chain.push(path.display().to_string());
        return Err(ThemeYamlError::at(
            "extends",
            format!("extends cycle: {}", chain.join(" → ")),
        ));
    }
    let source = std::fs::read_to_string(path)
        .map_err(|e| ThemeYamlError::at("", format!("cannot read {}: {e}", path.display())))?;
    let root: Value =
        serde_yaml::from_str(&source).map_err(|e| ThemeYamlError::at("", e.to_string()))?;
    stack.push(path.to_path_buf());
    let dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();
    let result = load_value(&root, &dir, stack, names, resolver, meta);
    stack.pop();
    result
}

/// One metadata value as a string: `name` and `description` are
/// strings; `version` also accepts a number.
fn meta_string(v: &Value, key: &str) -> Result<String> {
    match v {
        Value::String(s) => Ok(s.clone()),
        Value::Number(n) if key == "version" => Ok(n.to_string()),
        _ if key == "version" => Err(ThemeYamlError::at(key, "expected a string or number")),
        _ => Err(ThemeYamlError::at(key, "expected a string")),
    }
}

/// The inert metadata keys of a parsed document, for the registry
/// scan — reads the keys without validating the rest of the document.
pub(crate) fn read_meta(root: &Value) -> Result<ThemeYamlMeta> {
    let mut meta = ThemeYamlMeta::default();
    let Value::Mapping(map) = root else {
        return Ok(meta);
    };
    for key in ["name", "description", "version"] {
        if let Some(v) = map.get(Value::String(key.into())) {
            let s = meta_string(v, key)?;
            match key {
                "name" => meta.name = Some(s),
                "description" => meta.description = Some(s),
                _ => meta.version = Some(s),
            }
        }
    }
    Ok(meta)
}

/// Parse one document: validate the format header, collect the inert
/// metadata keys (kept only for the outermost document), resolve
/// `extends`, and parse the document's sections into a sparse part —
/// the kind rule then decides what the document loads as.
fn load_value(
    root: &Value,
    dir: &Path,
    stack: &mut Vec<PathBuf>,
    names: &mut Vec<String>,
    resolver: Option<Resolver>,
    mut meta: Option<&mut ThemeYamlMeta>,
) -> Result<Inner> {
    if matches!(root, Value::Null) {
        return Err(ThemeYamlError::at(
            "",
            "the document is empty — a theme file needs at least one key",
        ));
    }
    let mut map = Map::track("", root)?;
    // The format header is validated before anything else: a file
    // from a newer format may give `extends` different semantics too.
    if let Some(v) = map.take("api_version")? {
        // A non-string version (a bare float, say) is unsupported in
        // the same way a newer one is — the message names the
        // expected shape either way.
        let s = value::as_str(v, "api_version").unwrap_or("<not a string>");
        check_api_version(s)?;
    }
    let complete = map.take_bool("complete")?;
    for key in ["name", "description", "version"] {
        if let Some(v) = map.take(key)? {
            let s = meta_string(v, key)?;
            if let Some(meta) = &mut meta {
                match key {
                    "name" => meta.name = Some(s),
                    "description" => meta.description = Some(s),
                    _ => meta.version = Some(s),
                }
            }
        }
    }
    let target = resolve_extends(&mut map, dir, stack, names, resolver)?;
    let mut part = Box::new(ThemePart::default());
    apply_sections(&mut part, &mut map, target.as_ref())?;
    finish_document(complete, target, part)
}

/// The kind rule: what a document loads as, given its `complete`
/// key, what its `extends` resolved to, and its parsed part.
fn finish_document(
    complete: Option<bool>,
    target: Option<Inner>,
    part: Box<ThemePart>,
) -> Result<Inner> {
    match (complete, target) {
        (Some(true), None) => theme_result(Box::new(Theme::null().merge(&part))),
        (Some(true), Some(Inner::Theme(base))) => theme_result(Box::new(base.merge(&part))),
        (Some(true), Some(Inner::Part(_))) => Err(ThemeYamlError::at(
            "complete",
            "`complete: true` needs a theme base, but the `extends` target is a theme part",
        )),
        (Some(false), Some(Inner::Theme(_))) => Err(ThemeYamlError::at(
            "complete",
            "a document extending a theme is complete by construction — drop \
             `complete: false`, or extend a theme part",
        )),
        (None, Some(Inner::Theme(base))) => theme_result(Box::new(base.merge(&part))),
        (_, Some(Inner::Part(base))) => Ok(Inner::Part(Box::new(part.merged_over(&base)))),
        (_, None) => Ok(Inner::Part(part)),
    }
}

/// A theme-producing load is validated whole: named color references
/// resolve, and the merged palette holds no reference cycle. A part
/// load skips this — names it doesn't define resolve where it lands.
fn theme_result(theme: Box<Theme>) -> Result<Inner> {
    validate_theme_colors(&theme)?;
    // A direct self-loop means a self-reference found no inherited
    // definition to read — name it before the generic cycle check.
    for (name, def) in &theme.palette.named {
        let mut refs = Vec::new();
        fn refs_of(color: &ThemeColor, out: &mut Vec<String>) {
            match color {
                ThemeColor::Named(n) => out.push(n.clone()),
                ThemeColor::Mix(a, b, _, _) => {
                    refs_of(a, out);
                    refs_of(b, out);
                }
                ThemeColor::Alpha(inner, _) => refs_of(inner, out),
                _ => {}
            }
        }
        refs_of(def, &mut refs);
        if refs.iter().any(|r| r == name) {
            return Err(ThemeYamlError::at(
                format!("palette.named.{name}"),
                format!("`{name}` references itself but has no inherited definition"),
            ));
        }
    }
    check_reference_cycles(&theme.palette.named, false)?;
    Ok(Inner::Theme(theme))
}

/// The base an `extends` resolves to: a built-in variant by name, a
/// host-registry document by `@name`, or another file by path.
/// `None` when the document has no `extends` key.
fn resolve_extends(
    map: &mut Map,
    dir: &Path,
    stack: &mut Vec<PathBuf>,
    names: &mut Vec<String>,
    resolver: Option<Resolver>,
) -> Result<Option<Inner>> {
    let Some(extends) = map.take("extends")? else {
        return Ok(None);
    };
    let name = value::as_str(extends, "extends")?;
    let builtin: Option<fn() -> Theme> = match name {
        "default" => Some(Theme::default),
        "dark" => Some(Theme::dark),
        "minimal" => Some(Theme::minimal),
        "classic" => Some(Theme::classic),
        "bw" => Some(Theme::bw),
        "void" => Some(Theme::void),
        _ => None,
    };
    if let Some(build) = builtin {
        return Ok(Some(Inner::Theme(Box::new(build()))));
    }
    if let Some(at) = name.strip_prefix('@') {
        return load_resolved(at, dir, stack, names, resolver)
            .map(Some)
            .map_err(|e| e.prefixed(&format!("extends @{at}")));
    }
    let path = dir.join(name);
    let canonical = std::fs::canonicalize(&path).map_err(|e| {
        ThemeYamlError::at("extends", format!("cannot read {}: {e}", path.display()))
    })?;
    load_file(&canonical, stack, names, resolver, None)
        .map(Some)
        .map_err(|e| e.prefixed(&format!("extends {name}")))
}

/// Resolve an `extends: "@name"` through the host registry, guarding
/// against name cycles. The resolved document's own path-relative
/// `extends` resolve against the extending document's directory.
fn load_resolved(
    at: &str,
    dir: &Path,
    stack: &mut Vec<PathBuf>,
    names: &mut Vec<String>,
    resolver: Option<Resolver>,
) -> Result<Inner> {
    let Some(resolver) = resolver else {
        return Err(ThemeYamlError::at(
            "extends",
            format!(
                "`@{at}` names a host-registry theme, but no resolver was given — \
                 use load_theme_with_resolver"
            ),
        ));
    };
    let Some(theme_source) = resolver(at) else {
        return Err(ThemeYamlError::at(
            "extends",
            format!("unknown theme `@{at}` — the registry returned nothing for it"),
        ));
    };
    let dir = theme_source.dir.unwrap_or_else(|| dir.to_path_buf());
    let source = theme_source.source;
    if names.iter().any(|n| n == at) {
        let mut chain: Vec<String> = names.iter().map(|n| format!("@{n}")).collect();
        chain.push(format!("@{at}"));
        return Err(ThemeYamlError::at(
            "extends",
            format!("extends cycle: {}", chain.join(" → ")),
        ));
    }
    let root: Value =
        serde_yaml::from_str(&source).map_err(|e| ThemeYamlError::at("", e.to_string()))?;
    names.push(at.to_string());
    let result = load_value(&root, &dir, stack, names, Some(resolver), None);
    names.pop();
    result
}

// ─── Sections ────────────────────────────────────────────────────────────────

/// The palette element colors parse against: symbolic anchors and
/// `Named` references need nothing concrete, and a name the file
/// doesn't define passes through to resolution at application time.
const EMPTY_PALETTE: Palette = Palette {
    paper: crate::color::Color::BLACK,
    ink: crate::color::Color::BLACK,
    accent: crate::color::Color::BLACK,
    named: std::collections::BTreeMap::new(),
};

/// Parse a value that must be a map (the root elements are not
/// element slots, so `blank` is not meaningful on them).
fn parse_required_map<T: element::IntoPart>(
    value: &Value,
    palette: &Palette,
    path: &str,
    parse: impl Fn(&mut Map, &Palette, &str) -> Result<Sparse<T>>,
) -> Result<T::Part> {
    let mut map = Map::track(path, value)?;
    parse(&mut map, palette, path).map(Sparse::into_part)
}

/// Apply every theme section the file sets onto the part.
fn apply_sections(part: &mut ThemePart, map: &mut Map, base: Option<&Inner>) -> Result<()> {
    let mut parse_palette = EMPTY_PALETTE.clone();
    // Seed the names the `extends` base defines, so a reference to
    // one parses as a palette name — and outranks a CSS keyword of
    // the same spelling, per the spec's lookup order. The seed values
    // are placeholders: parsing is symbolic and only name recognition
    // reads this map.
    match base {
        Some(Inner::Theme(theme)) => {
            for name in theme.palette.named.keys() {
                parse_palette.named.insert(name.clone(), ThemeColor::Ink);
            }
        }
        Some(Inner::Part(base_part)) => {
            if let Some(palette) = &base_part.palette {
                for (name, def) in &palette.named {
                    if def.is_some() {
                        parse_palette.named.insert(name.clone(), ThemeColor::Ink);
                    }
                }
            }
        }
        None => {}
    }
    apply_palette(part, map, &mut parse_palette)?;
    let palette = &parse_palette;

    if let Some(v) = map.take("text")? {
        part.text = Some(parse_required_map(
            v,
            palette,
            "text",
            element::parse_text_element,
        )?);
    }
    if let Some(v) = map.take("line")? {
        part.line = Some(parse_required_map(
            v,
            palette,
            "line",
            element::parse_line_element,
        )?);
    }
    if let Some(v) = map.take("rect")? {
        part.rect = Some(parse_required_map(
            v,
            palette,
            "rect",
            element::parse_rect_element,
        )?);
    }
    if let Some(v) = map.take("title")? {
        part.title = Some(element::parse_slot(
            v,
            palette,
            "title",
            element::parse_text_element,
        )?);
    }
    if let Some(v) = map.take("subtitle")? {
        part.subtitle = Some(element::parse_slot(
            v,
            palette,
            "subtitle",
            element::parse_text_element,
        )?);
    }
    if let Some(v) = map.take("caption")? {
        part.caption = Some(element::parse_slot(
            v,
            palette,
            "caption",
            element::parse_text_element,
        )?);
    }
    if let Some(v) = map.take("text_align_to")? {
        part.text_align_to = Some(scalar::parse_align_to(v, "text_align_to")?);
    }
    if let Some(v) = map.take("background")? {
        part.background = Some(element::parse_slot(
            v,
            palette,
            "background",
            element::parse_rect_element,
        )?);
    }
    if let Some(v) = map.take("margin")? {
        part.margin = Some(scalar::parse_margin_part(v, "margin")?);
    }
    if let Some(v) = map.take("padding")? {
        part.padding = Some(scalar::parse_margin_part(v, "padding")?);
    }
    if let Some(s) = map.take_str("locale")? {
        part.locale = Some(crate::scales::Locale::from(s.to_string()));
    }
    if let Some(v) = map.take("rich_text")? {
        rich::parse_rich_text(part, v, palette)?;
    }
    if let Some(v) = map.take("plot")? {
        let mut plot = PlotThemePart::default();
        parse_plot(&mut plot, v, palette)?;
        part.plot = Some(plot);
    }
    if let Some(v) = map.take("table")? {
        let mut table_part = TableThemePart::default();
        table::parse_table(&mut table_part, v, palette)?;
        part.table = Some(table_part);
    }
    map.finish()?;
    Ok(())
}

/// Parse the `palette` block into a [`PalettePart`]: anchors
/// individually, `named` per entry (`none` removes one where the part
/// lands). A definition naming the entry it replaces is a deferred
/// self-reference — resolved against the palette in place when the
/// part is applied. Returns the palette subsequent sections parse
/// colors against: the file's own named entries, so a name the file
/// defines takes precedence over a CSS keyword.
fn apply_palette(part: &mut ThemePart, map: &mut Map, parse_palette: &mut Palette) -> Result<()> {
    let Some(v) = map.take("palette")? else {
        return Ok(());
    };
    let mut pmap = Map::track("palette", v)?;
    let mut palette_part = PalettePart::default();
    if let Some(c) = pmap.take("paper")? {
        palette_part.paper = Some(scalar::parse_concrete_color(c, "palette.paper")?);
    }
    if let Some(c) = pmap.take("ink")? {
        palette_part.ink = Some(scalar::parse_concrete_color(c, "palette.ink")?);
    }
    if let Some(c) = pmap.take("accent")? {
        palette_part.accent = Some(scalar::parse_concrete_color(c, "palette.accent")?);
    }
    if let Some(named) = pmap.take("named")? {
        let Value::Mapping(entries) = named else {
            return Err(ThemeYamlError::at("palette.named", "expected a map"));
        };
        // Register the names up front, so a definition may reference
        // a sibling defined later in the same map (and outrank a CSS
        // keyword). Definitions themselves still parse symbolically.
        for k in entries.keys() {
            let name = k
                .as_str()
                .ok_or_else(|| ThemeYamlError::at("palette.named", "non-string color name"))?;
            // The color grammar tokenizes names as `[A-Za-z0-9_]+`;
            // anything else could be defined but never referenced.
            if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                return Err(ThemeYamlError::at(
                    format!("palette.named.{name}"),
                    "color names may only contain letters, digits and `_`",
                ));
            }
            parse_palette
                .named
                .insert(name.to_string(), ThemeColor::Ink);
        }
        for (k, def) in entries {
            let name = k
                .as_str()
                .ok_or_else(|| ThemeYamlError::at("palette.named", "non-string color name"))?;
            let path = format!("palette.named.{name}");
            if matches!(def, Value::Null) {
                return Err(ThemeYamlError::at(
                    path,
                    "null is not meaningful here — use `none` to remove an entry where \
                     the part lands",
                ));
            }
            if matches!(def, Value::String(s) if s == "none") {
                palette_part.named.insert(name.to_string(), None);
                continue;
            }
            let color = scalar::parse_color(def, parse_palette, &path)?;
            palette_part.named.insert(name.to_string(), Some(color));
        }
    }
    // `named`'s own keys are color names — open-ended — but the
    // palette map itself is closed.
    pmap.finish()?;
    // A reference cycle *within the file* is a load error regardless
    // of where the part lands. Self-edges are exempt: a self-reference
    // reads the definition in place where the part is applied.
    let local: std::collections::BTreeMap<String, ThemeColor> = palette_part
        .named
        .iter()
        .filter_map(|(k, v)| v.clone().map(|c| (k.clone(), c)))
        .collect();
    check_reference_cycles(&local, true)?;
    part.palette = Some(palette_part);
    Ok(())
}

/// Error on a reference cycle through a named map. `allow_self`
/// exempts direct self-edges (a deferred self-reference, resolved at
/// application time); the post-merge check of a produced theme passes
/// `false`, since a self-loop there means the reference had no
/// inherited definition to read.
fn check_reference_cycles(
    named: &std::collections::BTreeMap<String, ThemeColor>,
    allow_self: bool,
) -> Result<()> {
    fn visit(
        name: &str,
        named: &std::collections::BTreeMap<String, ThemeColor>,
        allow_self: bool,
        stack: &mut Vec<String>,
    ) -> Result<()> {
        if let Some(pos) = stack.iter().position(|n| n == name) {
            let mut cycle: Vec<String> = stack[pos..].to_vec();
            cycle.push(name.to_string());
            return Err(ThemeYamlError::at(
                "palette.named",
                format!("reference cycle: {}", cycle.join(" → ")),
            ));
        }
        let Some(def) = named.get(name) else {
            return Ok(());
        };
        stack.push(name.to_string());
        fn refs(color: &ThemeColor, out: &mut Vec<String>) {
            match color {
                ThemeColor::Named(n) => out.push(n.clone()),
                ThemeColor::Mix(a, b, _, _) => {
                    refs(a, out);
                    refs(b, out);
                }
                ThemeColor::Alpha(inner, _) => refs(inner, out),
                _ => {}
            }
        }
        let mut referenced = Vec::new();
        refs(def, &mut referenced);
        for r in referenced {
            if allow_self && r == name {
                continue;
            }
            visit(&r, named, allow_self, stack)?;
        }
        stack.pop();
        Ok(())
    }
    for name in named.keys() {
        visit(name, named, allow_self, &mut Vec::new())?;
    }
    Ok(())
}

/// Every `Named` reference a produced theme makes must name an entry
/// its palette holds — the post-merge counterpart of parse-time
/// validation, now that parsing is base-less.
fn validate_theme_colors(theme: &Theme) -> Result<()> {
    let mut missing: Vec<String> = Vec::new();
    super::walk::for_each_theme_color(theme, &mut |color| {
        let mut stack = vec![color];
        while let Some(c) = stack.pop() {
            match c {
                ThemeColor::Named(n) => {
                    if !theme.palette.named.contains_key(n) {
                        missing.push(n.clone());
                    }
                }
                ThemeColor::Mix(a, b, _, _) => {
                    stack.push(a);
                    stack.push(b);
                }
                ThemeColor::Alpha(inner, _) => stack.push(inner),
                _ => {}
            }
        }
    });
    missing.sort();
    missing.dedup();
    if let Some(first) = missing.first() {
        return Err(ThemeYamlError::at(
            "palette.named",
            format!("unknown palette color `{first}` — not defined by the theme's palette"),
        ));
    }
    Ok(())
}

// ─── Plot section ──────────────────────────────────────────────────

/// Blank every element slot of an axis part — non-element fields
/// (lengths, locations) are inert once nothing draws.
fn blank_axis_slots(axis: &mut AxisThemePart) {
    axis.title = Some(Element::Blank);
    axis.text = Some(Element::Blank);
    axis.line = Some(Element::Blank);
    axis.ticks = Some(Element::Blank);
    axis.ticks_minor = Some(Element::Blank);
}

/// Blank every element slot a legend part carries, except slots the
/// document states — a `Blank` here would veto the exemption at
/// resolve time.
fn blank_legend(legend: &mut LegendThemePart) {
    if legend.background.is_none() {
        legend.background = Some(Element::Blank);
    }
    if legend.title.is_none() {
        legend.title = Some(Element::Blank);
    }
    let axis = legend.axis.get_or_insert_with(Default::default);
    blank_axis_slots_conditional(axis);
    let key = legend.key.get_or_insert_with(Default::default);
    if key.frame.is_none() {
        key.frame = Some(Element::Blank);
    }
    let bar = legend.bar.get_or_insert_with(Default::default);
    if bar.frame.is_none() {
        bar.frame = Some(Element::Blank);
    }
}

/// [`blank_axis_slots`], skipping slots the document states.
fn blank_axis_slots_conditional(axis: &mut AxisThemePart) {
    for slot in [&mut axis.title, &mut axis.text] {
        if slot.is_none() {
            *slot = Some(Element::Blank);
        }
    }
    for slot in [&mut axis.line, &mut axis.ticks, &mut axis.ticks_minor] {
        if slot.is_none() {
            *slot = Some(Element::Blank);
        }
    }
}

/// Blank a `PerAxisPart`'s unstated slots, leaf layer only. The
/// per-field cascade lets a `Blank` anywhere in the chain veto the
/// whole slot, so a leaf is left alone when the slot is stated at the
/// leaf, its channel, or `all` — otherwise the blank would silence
/// that exemption: `axis: { blank: true, x: { title: … } }` must
/// leave both `x` titles drawable.
fn blank_per_axis(axis: &mut PerAxisPart) {
    macro_rules! expand {
        ($($field:ident),+) => {$(
            let stated_all = axis.all.$field.is_some();
            for ch in 0..2 {
                let stated = stated_all || axis.by_channel[ch].$field.is_some();
                for cell in &mut axis.by_channel_side[ch] {
                    if !stated && cell.$field.is_none() {
                        cell.$field = Some(Element::Blank);
                    }
                }
            }
        )+};
    }
    expand!(title, text, line, ticks, ticks_minor);
}

/// Blank one channel's unstated slots, leaf layer only — the scoped
/// form of [`blank_per_axis`] for `x: { blank: true, … }`, where a
/// slot stated at the channel layer is the exemption.
fn blank_axis_channel(axis: &mut PerAxisPart, ch: usize) {
    macro_rules! expand {
        ($($field:ident),+) => {$(
            let stated = axis.by_channel[ch].$field.is_some();
            for cell in &mut axis.by_channel_side[ch] {
                if !stated && cell.$field.is_none() {
                    cell.$field = Some(Element::Blank);
                }
            }
        )+};
    }
    expand!(title, text, line, ticks, ticks_minor);
}

/// Blank a `PerChannel` part's unstated channels — the leaf
/// (`by_channel`) level only, for the same reason as
/// [`blank_per_axis`]: a channel whose element the document states
/// anywhere is the exemption.
fn blank_per_channel<P>(channel: &mut PerChannel<P>) {
    let stated_all = !matches!(channel.all, Element::Inherit);
    for slot in &mut channel.by_channel {
        if !stated_all && matches!(slot, Element::Inherit) {
            *slot = Element::Blank;
        }
    }
}

/// Blank a `Sided` part's unstated slots — the leaf
/// (`by_channel_side`) level only, for the same reason as
/// [`blank_per_axis`]: a slot stated at the leaf, its channel, or
/// `all` is the exemption and must not be vetoed.
fn blank_sided<P>(sided: &mut Sided<P>) {
    let stated_all = !matches!(sided.all, Element::Inherit);
    for ch in 0..2 {
        let stated = stated_all || !matches!(sided.by_channel[ch], Element::Inherit);
        for slot in &mut sided.by_channel_side[ch] {
            if !stated && matches!(slot, Element::Inherit) {
                *slot = Element::Blank;
            }
        }
    }
}

/// Blank every element slot in the plot sub-theme part, except slots
/// the document states — each sub-expansion leaves exemptions alone
/// (see `blank_per_axis`).
fn blank_plot(plot: &mut PlotThemePart) {
    if plot.panel_background.is_none() {
        plot.panel_background = Some(Element::Blank);
    }
    if plot.panel_border.is_none() {
        plot.panel_border = Some(Element::Blank);
    }
    blank_per_channel(plot.panel_grid_major.get_or_insert_with(Default::default));
    blank_per_channel(plot.panel_grid_minor.get_or_insert_with(Default::default));
    blank_per_axis(plot.axis.get_or_insert_with(Default::default));
    blank_legend(plot.legend.get_or_insert_with(Default::default));
    blank_sided(plot.strip_background.get_or_insert_with(Default::default));
    blank_sided(plot.strip_text.get_or_insert_with(Default::default));
}

/// The `plot` section: panel chrome, axes, legends, strips and geom
/// defaults.
fn parse_plot(plot: &mut PlotThemePart, value: &Value, palette: &Palette) -> Result<()> {
    if matches!(value, Value::String(s) if s == "blank") {
        blank_plot(plot);
        return Ok(());
    }
    let mut map = Map::track("plot", value)?;
    // Blank expansion runs after the sibling keys parse, so a slot
    // they state is left alone as an exemption (see `blank_plot`).
    let blank_all = map.take_bool("blank")? == Some(true);
    if let Some(v) = map.take("panel")? {
        parse_panel(plot, v, palette)?;
    }
    if let Some(v) = map.take("axis")? {
        parse_per_axis(
            plot.axis.get_or_insert_with(Default::default),
            v,
            palette,
            "plot.axis",
        )?;
    }
    if let Some(v) = map.take("legend")? {
        parse_legend(plot, v, palette, "plot.legend")?;
    }
    if let Some(v) = map.take("legend_variants")? {
        let Value::Mapping(entries) = v else {
            return Err(ThemeYamlError::at("plot.legend_variants", "expected a map"));
        };
        for (k, variant) in entries {
            let name = k
                .as_str()
                .ok_or_else(|| ThemeYamlError::at("plot.legend_variants", "non-string key"))?;
            let path = format!("plot.legend_variants.{name}");
            // `none` removes the variant where the part lands.
            if matches!(variant, Value::String(s) if s == "none") {
                plot.legend_variants.insert(name.to_string(), None);
                continue;
            }
            // A variant only states its differences — where the part
            // lands it merges over the variant of the same name, or
            // over the base legend.
            let mut legend = LegendThemePart::default();
            if matches!(variant, Value::String(s) if s == "blank") {
                blank_legend(&mut legend);
            } else {
                let mut vmap = Map::track(&path, variant)?;
                if vmap.take_bool("blank")? == Some(true) {
                    blank_legend(&mut legend);
                }
                parse_legend_fields(&mut legend, &mut vmap, palette, &path)?;
                vmap.finish()?;
            }
            plot.legend_variants.insert(name.to_string(), Some(legend));
        }
    }
    if let Some(v) = map.take("strip")? {
        parse_strip(plot, v, palette)?;
    }
    if let Some(v) = map.take("geom")? {
        let mut geom_map = Map::track("plot.geom", v)?;
        parse_geom(
            plot.geom.get_or_insert_with(Default::default),
            &mut geom_map,
            palette,
        )?;
    }
    map.finish()?;
    if blank_all {
        blank_plot(plot);
    }
    Ok(())
}

/// The `plot.panel` group: background, border and the two grid
/// levels.
fn parse_panel(plot: &mut PlotThemePart, value: &Value, palette: &Palette) -> Result<()> {
    if matches!(value, Value::String(s) if s == "blank") {
        plot.panel_background = Some(Element::Blank);
        plot.panel_border = Some(Element::Blank);
        blank_per_channel(plot.panel_grid_major.get_or_insert_with(Default::default));
        blank_per_channel(plot.panel_grid_minor.get_or_insert_with(Default::default));
        return Ok(());
    }
    let mut map = Map::track("plot.panel", value)?;
    // Blank expansion runs after the sibling keys parse, so a slot
    // they state is left alone as an exemption.
    let blank_all = map.take_bool("blank")? == Some(true);
    if let Some(v) = map.take("background")? {
        plot.panel_background = Some(element::parse_slot(
            v,
            palette,
            "plot.panel.background",
            element::parse_rect_element,
        )?);
    }
    if let Some(v) = map.take("border")? {
        plot.panel_border = Some(element::parse_slot(
            v,
            palette,
            "plot.panel.border",
            element::parse_rect_element,
        )?);
    }
    if let Some(v) = map.take("grid")? {
        if matches!(v, Value::String(s) if s == "blank") {
            blank_per_channel(plot.panel_grid_major.get_or_insert_with(Default::default));
            blank_per_channel(plot.panel_grid_minor.get_or_insert_with(Default::default));
        } else {
            let mut grid = Map::track("plot.panel.grid", v)?;
            if let Some(major) = grid.take("major")? {
                parse_per_channel(
                    plot.panel_grid_major.get_or_insert_with(Default::default),
                    major,
                    palette,
                    "plot.panel.grid.major",
                )?;
            }
            if let Some(minor) = grid.take("minor")? {
                parse_per_channel(
                    plot.panel_grid_minor.get_or_insert_with(Default::default),
                    minor,
                    palette,
                    "plot.panel.grid.minor",
                )?;
            }
            grid.finish()?;
        }
    }
    map.finish()?;
    if blank_all {
        if plot.panel_background.is_none() {
            plot.panel_background = Some(Element::Blank);
        }
        if plot.panel_border.is_none() {
            plot.panel_border = Some(Element::Blank);
        }
        blank_per_channel(plot.panel_grid_major.get_or_insert_with(Default::default));
        blank_per_channel(plot.panel_grid_minor.get_or_insert_with(Default::default));
    }
    Ok(())
}

/// A `PerChannel` container — `{ all, x, y }` with `theta` / `radius`
/// aliases — over line-element slots.
fn parse_per_channel(
    channel: &mut PerChannel<LineElementPart>,
    value: &Value,
    palette: &Palette,
    path: &str,
) -> Result<()> {
    if matches!(value, Value::String(s) if s == "blank") {
        blank_per_channel(channel);
        return Ok(());
    }
    let mut map = Map::track(path, value)?;
    if map.take_bool("blank")? == Some(true) {
        blank_per_channel(channel);
    }
    if let Some(v) = map.take("all")? {
        channel.all = element::parse_slot(
            v,
            palette,
            &format!("{path}.all"),
            element::parse_line_element,
        )?;
    }
    let mut channel_seen = [false; 2];
    for (key, ch) in [("x", 0usize), ("y", 1), ("theta", 0), ("radius", 1)] {
        if let Some(v) = map.take(key)? {
            if channel_seen[ch] {
                let alias = if ch == 0 {
                    "x` and `theta"
                } else {
                    "y` and `radius"
                };
                return Err(ThemeYamlError::at(
                    format!("{path}.{key}"),
                    format!("`{alias}` are aliases for the same channel — use only one"),
                ));
            }
            channel_seen[ch] = true;
            channel.by_channel[ch] = element::parse_slot(
                v,
                palette,
                &format!("{path}.{key}"),
                element::parse_line_element,
            )?;
        }
    }
    map.finish()?;
    Ok(())
}

/// A `Sided` container — `{ all, x: { top, bottom }, y: { left,
/// right } }` with `theta` / `radius` aliases and side keys accepted
/// at the top level for the "every bottom strip" case.
fn parse_sided<T: element::IntoPart>(
    sided: &mut Sided<T::Part>,
    value: &Value,
    palette: &Palette,
    path: &str,
    parse: impl Fn(&mut Map, &Palette, &str) -> Result<Sparse<T>> + Copy,
) -> Result<()> {
    if matches!(value, Value::String(s) if s == "blank") {
        blank_sided(sided);
        return Ok(());
    }
    let mut map = Map::track(path, value)?;
    // Blank expansion runs after the sibling keys parse, so a slot
    // they state is left alone as an exemption (see `blank_sided`).
    let blank_all = map.take_bool("blank")? == Some(true);
    if let Some(v) = map.take("all")? {
        sided.all = element::parse_slot(v, palette, &format!("{path}.all"), parse)?;
    }
    // Channel groups: `x` takes top / bottom, `y` takes left / right.
    let mut channel_seen = [false; 2];
    for (key, ch, sides) in [
        ("x", 0usize, ["bottom", "top"]),
        ("theta", 0, ["bottom", "top"]),
        ("y", 1, ["left", "right"]),
        ("radius", 1, ["left", "right"]),
    ] {
        if let Some(v) = map.take(key)? {
            let cpath = format!("{path}.{key}");
            if channel_seen[ch] {
                let alias = if ch == 0 {
                    "x` and `theta"
                } else {
                    "y` and `radius"
                };
                return Err(ThemeYamlError::at(
                    cpath,
                    format!("`{alias}` are aliases for the same channel — use only one"),
                ));
            }
            channel_seen[ch] = true;
            let mut channel_map = Map::track(&cpath, v)?;
            for (side_idx, side_name) in sides.iter().enumerate() {
                if let Some(sv) = channel_map.take(side_name)? {
                    sided.by_channel_side[ch][side_idx] =
                        element::parse_slot(sv, palette, &format!("{cpath}.{side_name}"), parse)?;
                }
            }
            channel_map.finish()?;
        }
    }
    // Side keys at the container level are sugar for the matching
    // (channel, side) slot: bottom = (0, 0), top = (0, 1),
    // left = (1, 0), right = (1, 1).
    for (key, ch, side_idx) in [
        ("bottom", 0usize, 0usize),
        ("top", 0, 1),
        ("left", 1, 0),
        ("right", 1, 1),
    ] {
        if let Some(v) = map.take(key)? {
            sided.by_channel_side[ch][side_idx] =
                element::parse_slot(v, palette, &format!("{path}.{key}"), parse)?;
        }
    }
    map.finish()?;
    if blank_all {
        blank_sided(sided);
    }
    Ok(())
}

/// A `PerAxis` cascade — `all`, `x` / `y` (with `theta` / `radius`
/// aliases) and per-side nesting under them, with `blank` /
/// `blank: true` blanking the whole axis subtree.
fn parse_per_axis(
    per_axis: &mut PerAxisPart,
    value: &Value,
    palette: &Palette,
    path: &str,
) -> Result<()> {
    if matches!(value, Value::String(s) if s == "blank") {
        blank_per_axis(per_axis);
        return Ok(());
    }
    let mut map = Map::track(path, value)?;
    // Blank expansion runs after the sibling keys parse, so a slot
    // they state is left alone as an exemption (see `blank_per_axis`).
    let blank_all = map.take_bool("blank")? == Some(true);
    let mut blank_channels = [false; 2];
    if let Some(v) = map.take("all")? {
        parse_axis_value(&mut per_axis.all, v, palette, &format!("{path}.all"))?;
    }
    let mut channel_seen = [false; 2];
    for (key, ch, sides) in [
        ("x", 0usize, ["bottom", "top"]),
        ("theta", 0, ["bottom", "top"]),
        ("y", 1, ["left", "right"]),
        ("radius", 1, ["left", "right"]),
    ] {
        if let Some(v) = map.take(key)? {
            let cpath = format!("{path}.{key}");
            if channel_seen[ch] {
                let alias = if ch == 0 {
                    "x` and `theta"
                } else {
                    "y` and `radius"
                };
                return Err(ThemeYamlError::at(
                    cpath,
                    format!("`{alias}` are aliases for the same channel — use only one"),
                ));
            }
            channel_seen[ch] = true;
            if matches!(v, Value::String(s) if s == "blank") {
                blank_channels[ch] = true;
                continue;
            }
            let mut channel_map = Map::track(&cpath, v)?;
            if channel_map.take_bool("blank")? == Some(true) {
                blank_channels[ch] = true;
            }
            // Field keys apply to the channel layer; side keys nest
            // one level deeper.
            parse_axis_theme_map_scoped(
                &mut per_axis.by_channel[ch],
                &mut channel_map,
                palette,
                &cpath,
            )?;
            for (side_idx, side_name) in sides.iter().enumerate() {
                if let Some(sv) = channel_map.take(side_name)? {
                    parse_axis_value(
                        &mut per_axis.by_channel_side[ch][side_idx],
                        sv,
                        palette,
                        &format!("{cpath}.{side_name}"),
                    )?;
                }
            }
            channel_map.finish()?;
        }
    }
    map.finish()?;
    if blank_all {
        blank_per_axis(per_axis);
    } else {
        for (ch, blank) in blank_channels.iter().enumerate() {
            if *blank {
                blank_axis_channel(per_axis, ch);
            }
        }
    }
    Ok(())
}

/// An axis theme value: `blank` hides its element slots, a map parses
/// per field.
fn parse_axis_value(
    axis: &mut AxisThemePart,
    value: &Value,
    palette: &Palette,
    path: &str,
) -> Result<()> {
    if matches!(value, Value::String(s) if s == "blank") {
        blank_axis_slots(axis);
        return Ok(());
    }
    let mut map = Map::track(path, value)?;
    parse_axis_theme_map_scoped(axis, &mut map, palette, path)?;
    map.finish()?;
    Ok(())
}

/// The `AxisTheme` field keys, minus the `blank` handling of the
/// container above (a channel map shares them with its side keys).
fn parse_axis_theme_map_scoped(
    axis: &mut AxisThemePart,
    map: &mut Map,
    palette: &Palette,
    path: &str,
) -> Result<()> {
    if let Some(v) = map.take("title")? {
        axis.title = Some(element::parse_slot(
            v,
            palette,
            &format!("{path}.title"),
            element::parse_text_element,
        )?);
    }
    if let Some(v) = map.take("text")? {
        axis.text = Some(element::parse_slot(
            v,
            palette,
            &format!("{path}.text"),
            element::parse_text_element,
        )?);
    }
    if let Some(v) = map.take("line")? {
        axis.line = Some(element::parse_slot(
            v,
            palette,
            &format!("{path}.line"),
            element::parse_line_element,
        )?);
    }
    if let Some(v) = map.take("ticks")? {
        axis.ticks = Some(element::parse_slot(
            v,
            palette,
            &format!("{path}.ticks"),
            element::parse_line_element,
        )?);
    }
    if let Some(v) = map.take("ticks_minor")? {
        axis.ticks_minor = Some(element::parse_slot(
            v,
            palette,
            &format!("{path}.ticks_minor"),
            element::parse_line_element,
        )?);
    }
    for (key, slot) in [
        ("tick_length", &mut axis.tick_length),
        ("tick_length_minor", &mut axis.tick_length_minor),
        ("tick_gap", &mut axis.tick_gap),
        ("title_gap", &mut axis.title_gap),
    ] {
        match map.take_resettable(key)? {
            value::Taken::Absent => {}
            value::Taken::Reset => *slot = Some(None),
            value::Taken::Value(v) => {
                *slot = Some(Some(scalar::parse_length(v, &format!("{path}.{key}"))?))
            }
        }
    }
    for (key, slot) in [
        ("title_location", &mut axis.title_location),
        ("label_location", &mut axis.label_location),
    ] {
        match map.take_resettable(key)? {
            value::Taken::Absent => {}
            value::Taken::Reset => *slot = Some(None),
            value::Taken::Value(v) => {
                *slot = Some(Some(scalar::parse_title_location(
                    v,
                    &format!("{path}.{key}"),
                )?))
            }
        }
    }
    Ok(())
}

/// The `plot.legend` map on the theme's own legend — `spacing` and
/// `gap` land on the plot part, everything else on the legend part.
fn parse_legend(
    plot: &mut PlotThemePart,
    value: &Value,
    palette: &Palette,
    path: &str,
) -> Result<()> {
    if matches!(value, Value::String(s) if s == "blank") {
        blank_legend(plot.legend.get_or_insert_with(Default::default));
        return Ok(());
    }
    let mut map = Map::track(path, value)?;
    if map.take_bool("blank")? == Some(true) {
        blank_legend(plot.legend.get_or_insert_with(Default::default));
    }
    if let Some(v) = map.take("spacing")? {
        plot.legend_spacing = Some(scalar::parse_length(v, &format!("{path}.spacing"))?);
    }
    if let Some(v) = map.take("gap")? {
        plot.legend_gap = Some(scalar::parse_length(v, &format!("{path}.gap"))?);
    }
    parse_legend_fields(
        plot.legend.get_or_insert_with(Default::default),
        &mut map,
        palette,
        path,
    )?;
    map.finish()?;
    Ok(())
}

/// The `LegendTheme` field keys of a legend map.
fn parse_legend_fields(
    legend: &mut LegendThemePart,
    map: &mut Map,
    palette: &Palette,
    path: &str,
) -> Result<()> {
    if let Some(v) = map.take("background")? {
        legend.background = Some(element::parse_slot(
            v,
            palette,
            &format!("{path}.background"),
            element::parse_rect_element,
        )?);
    }
    if let Some(v) = map.take("title")? {
        legend.title = Some(element::parse_slot(
            v,
            palette,
            &format!("{path}.title"),
            element::parse_text_element,
        )?);
    }
    // `text` is sugar for the key labels — the shared axis theme's
    // `text` slot.
    if let Some(v) = map.take("text")? {
        legend.axis.get_or_insert_with(Default::default).text = Some(element::parse_slot(
            v,
            palette,
            &format!("{path}.text"),
            element::parse_text_element,
        )?);
    }
    if let Some(v) = map.take("margin")? {
        let parsed = scalar::parse_margin_part(v, &format!("{path}.margin"))?;
        legend.margin = Some(match legend.margin {
            Some(ref existing) => parsed.cascade(existing),
            None => parsed,
        });
    }
    if let Some(v) = map.take("padding")? {
        let parsed = scalar::parse_margin_part(v, &format!("{path}.padding"))?;
        legend.padding = Some(match legend.padding {
            Some(ref existing) => parsed.cascade(existing),
            None => parsed,
        });
    }
    if let Some(v) = map.take("direction")? {
        let dpath = format!("{path}.direction");
        legend.direction = Some(match value::as_str(v, &dpath)? {
            "auto" => crate::plot::theme::Direction::Auto,
            "horizontal" => crate::plot::theme::Direction::Horizontal,
            "vertical" => crate::plot::theme::Direction::Vertical,
            other => {
                return Err(ThemeYamlError::at(
                    &dpath,
                    format!("unknown direction `{other}` (expected auto, horizontal or vertical)"),
                ))
            }
        });
    }
    if let Some(v) = map.take("axis")? {
        parse_axis_value(
            legend.axis.get_or_insert_with(Default::default),
            v,
            palette,
            &format!("{path}.axis"),
        )?;
    }
    if let Some(v) = map.take("key")? {
        let kpath = format!("{path}.key");
        if matches!(v, Value::String(s) if s == "blank") {
            legend.key.get_or_insert_with(Default::default).frame = Some(Element::Blank);
        } else {
            let mut key = Map::track(&kpath, v)?;
            let key_part = legend.key.get_or_insert_with(Default::default);
            if let Some(f) = key.take("frame")? {
                key_part.frame = Some(element::parse_slot(
                    f,
                    palette,
                    &format!("{kpath}.frame"),
                    element::parse_rect_element,
                )?);
            }
            if let Some(w) = take_opt_length(&mut key, "width", &kpath)? {
                key_part.width = Some(w);
            }
            if let Some(h) = take_opt_length(&mut key, "height", &kpath)? {
                key_part.height = Some(h);
            }
            if let Some(s) = key.take("spacing")? {
                key_part.spacing = Some(scalar::parse_length(s, &format!("{kpath}.spacing"))?);
            }
            key.finish()?;
        }
    }
    if let Some(v) = map.take("bar")? {
        let bpath = format!("{path}.bar");
        if matches!(v, Value::String(s) if s == "blank") {
            legend.bar.get_or_insert_with(Default::default).frame = Some(Element::Blank);
        } else {
            let mut bar = Map::track(&bpath, v)?;
            let bar_part = legend.bar.get_or_insert_with(Default::default);
            if let Some(l) = take_opt_length(&mut bar, "length", &bpath)? {
                bar_part.length = Some(l);
            }
            if let Some(w) = take_opt_length(&mut bar, "width", &bpath)? {
                bar_part.width = Some(w);
            }
            if let Some(f) = bar.take("frame")? {
                bar_part.frame = Some(element::parse_slot(
                    f,
                    palette,
                    &format!("{bpath}.frame"),
                    element::parse_rect_element,
                )?);
            }
            bar.finish()?;
        }
    }
    Ok(())
}

/// The `plot.strip` group: background, text and padding.
fn parse_strip(plot: &mut PlotThemePart, value: &Value, palette: &Palette) -> Result<()> {
    if matches!(value, Value::String(s) if s == "blank") {
        blank_sided(plot.strip_background.get_or_insert_with(Default::default));
        blank_sided(plot.strip_text.get_or_insert_with(Default::default));
        return Ok(());
    }
    let mut map = Map::track("plot.strip", value)?;
    // Blank expansion runs after the sibling keys parse, so a slot
    // they state is left alone as an exemption (see `blank_sided`).
    let blank_all = map.take_bool("blank")? == Some(true);
    if let Some(v) = map.take("background")? {
        parse_sided(
            plot.strip_background.get_or_insert_with(Default::default),
            v,
            palette,
            "plot.strip.background",
            element::parse_rect_element,
        )?;
    }
    if let Some(v) = map.take("text")? {
        parse_sided(
            plot.strip_text.get_or_insert_with(Default::default),
            v,
            palette,
            "plot.strip.text",
            element::parse_text_element,
        )?;
    }
    if let Some(v) = map.take("padding")? {
        let parsed = scalar::parse_margin_part(v, "plot.strip.padding")?;
        plot.strip_padding = Some(match plot.strip_padding {
            Some(ref existing) => parsed.cascade(existing),
            None => parsed,
        });
    }
    map.finish()?;
    if blank_all {
        blank_sided(plot.strip_background.get_or_insert_with(Default::default));
        blank_sided(plot.strip_text.get_or_insert_with(Default::default));
    }
    Ok(())
}

/// A tri-state `Option<ThemeColor>` field on a geom default: key
/// absent leaves the base, `none` or `null` sets `None`, a color sets
/// `Some`.
fn take_geom_color(
    map: &mut Map,
    key: &str,
    palette: &Palette,
    path: &str,
) -> Result<Option<Option<ThemeColor>>> {
    match map.take_resettable(key)? {
        value::Taken::Absent => Ok(None),
        value::Taken::Reset => Ok(Some(None)),
        value::Taken::Value(v) => {
            scalar::parse_color_or_none(v, palette, &format!("{path}.{key}")).map(Some)
        }
    }
}

/// A tri-state pt field on a geom or legend default: key absent
/// leaves the base, `null` sets `None` (the draw-time format
/// constant reads through), a value sets `Some`.
fn take_opt_pt(map: &mut Map, key: &str, path: &str) -> Result<Option<Option<f64>>> {
    match map.take_resettable(key)? {
        value::Taken::Absent => Ok(None),
        value::Taken::Reset => Ok(Some(None)),
        value::Taken::Value(v) => Ok(Some(Some(scalar::parse_pt(v, &format!("{path}.{key}"))?))),
    }
}

/// A tri-state unitless-number field (`anchor_x` / `anchor_y` /
/// `opacity`), same convention as [`take_opt_pt`].
fn take_opt_num(map: &mut Map, key: &str, path: &str) -> Result<Option<Option<f64>>> {
    match map.take_resettable(key)? {
        value::Taken::Absent => Ok(None),
        value::Taken::Reset => Ok(Some(None)),
        value::Taken::Value(v) => Ok(Some(Some(value::as_f64(v, &format!("{path}.{key}"))?))),
    }
}

/// A tri-state `Length` field (legend key / bar dimensions), same
/// convention as [`take_opt_pt`].
fn take_opt_length(map: &mut Map, key: &str, path: &str) -> Result<Option<Option<Length>>> {
    match map.take_resettable(key)? {
        value::Taken::Absent => Ok(None),
        value::Taken::Reset => Ok(Some(None)),
        value::Taken::Value(v) => Ok(Some(Some(scalar::parse_length(
            v,
            &format!("{path}.{key}"),
        )?))),
    }
}

/// A tri-state font-weight field, same convention as [`take_opt_pt`].
fn take_opt_weight(map: &mut Map, key: &str, path: &str) -> Result<Option<Option<u16>>> {
    match map.take_resettable(key)? {
        value::Taken::Absent => Ok(None),
        value::Taken::Reset => Ok(Some(None)),
        value::Taken::Value(v) => Ok(Some(Some(scalar::parse_weight(
            v,
            &format!("{path}.{key}"),
        )?))),
    }
}

/// Stroke-only geom defaults (`line`, `segment`, `bspline`).
fn parse_line_defaults(
    defaults: &mut super::LineDefaultsPart,
    map: &mut Map,
    palette: &Palette,
    path: &str,
) -> Result<()> {
    if let Some(c) = take_geom_color(map, "stroke", palette, path)? {
        defaults.stroke = Some(c);
    }
    if let Some(w) = take_opt_pt(map, "width", path)? {
        defaults.linewidth_pt = Some(w);
    }
    if let Some(v) = map.take("cap")? {
        defaults.cap = Some(scalar::parse_cap(v, &format!("{path}.cap"))?);
    }
    if let Some(v) = map.take("join")? {
        defaults.join = Some(scalar::parse_join(v, &format!("{path}.join"))?);
    }
    map.finish()?;
    Ok(())
}

/// Fill + stroke geom defaults (`polygon`, `rect`, `ellipse`,
/// `wedge`, `ribbon`, `ribbon_bspline`).
fn parse_shape_defaults(
    defaults: &mut super::ShapeDefaultsPart,
    map: &mut Map,
    palette: &Palette,
    path: &str,
) -> Result<()> {
    if let Some(c) = take_geom_color(map, "fill", palette, path)? {
        defaults.fill = Some(c);
    }
    if let Some(c) = take_geom_color(map, "stroke", palette, path)? {
        defaults.stroke = Some(c);
    }
    if let Some(w) = take_opt_pt(map, "width", path)? {
        defaults.linewidth_pt = Some(w);
    }
    if let Some(v) = map.take("cap")? {
        defaults.cap = Some(scalar::parse_cap(v, &format!("{path}.cap"))?);
    }
    if let Some(v) = map.take("join")? {
        defaults.join = Some(scalar::parse_join(v, &format!("{path}.join"))?);
    }
    map.finish()?;
    Ok(())
}

/// The fields `TextDefaultsPart` and `TextFitDefaultsPart` share.
fn parse_text_geom_fields(
    map: &mut Map,
    palette: &Palette,
    path: &str,
    fields: &mut TextGeomFields,
) -> Result<()> {
    if let Some(w) = take_opt_weight(map, "weight", path)? {
        *fields.weight = Some(w);
    }
    if let Some(c) = take_geom_color(map, "fill", palette, path)? {
        *fields.fill = Some(c);
    }
    if let Some(bg_fill) = fields.bg_fill.as_deref_mut() {
        if let Some(c) = take_geom_color(map, "bg_fill", palette, path)? {
            *bg_fill = Some(c);
        }
    }
    if let Some(bg_stroke) = fields.bg_stroke.as_deref_mut() {
        if let Some(c) = take_geom_color(map, "bg_stroke", palette, path)? {
            *bg_stroke = Some(c);
        }
    }
    if let Some(bg_linewidth_pt) = fields.bg_linewidth_pt.as_deref_mut() {
        if let Some(w) = take_opt_pt(map, "bg_linewidth", path)? {
            *bg_linewidth_pt = Some(w);
        }
    }
    if let Some(v) = map.take("tracking")? {
        *fields.tracking = Some(value::as_f64(v, &format!("{path}.tracking"))?);
    }
    if let Some(v) = map.take("underline")? {
        *fields.underline = Some(scalar::parse_bool(v, &format!("{path}.underline"))?);
    }
    if let Some(v) = map.take("strikethrough")? {
        *fields.strikethrough = Some(scalar::parse_bool(v, &format!("{path}.strikethrough"))?);
    }
    if let Some(c) = take_geom_color(map, "text_stroke", palette, path)? {
        *fields.text_stroke = Some(c);
    }
    if let Some(w) = take_opt_pt(map, "text_linewidth", path)? {
        *fields.text_linewidth_pt = Some(w);
    }
    if let Some(v) = map.take("markdown")? {
        *fields.markdown = Some(scalar::parse_bool(v, &format!("{path}.markdown"))?);
    }
    Ok(())
}

/// Mutable views onto the fields `TextDefaultsPart` /
/// `TextPathDefaultsPart` / `TextFitDefaultsPart` share, so one
/// parser covers all three. The `bg_*` fields are views only where
/// the part carries them — `None` for `TextPathDefaultsPart`, and
/// the parser never takes those keys, so they surface as unknown.
struct TextGeomFields<'a> {
    weight: &'a mut Option<Option<u16>>,
    fill: &'a mut Option<Option<ThemeColor>>,
    bg_fill: Option<&'a mut Option<Option<ThemeColor>>>,
    bg_stroke: Option<&'a mut Option<Option<ThemeColor>>>,
    bg_linewidth_pt: Option<&'a mut Option<Option<f64>>>,
    tracking: &'a mut Option<f64>,
    underline: &'a mut Option<bool>,
    strikethrough: &'a mut Option<bool>,
    text_stroke: &'a mut Option<Option<ThemeColor>>,
    text_linewidth_pt: &'a mut Option<Option<f64>>,
    markdown: &'a mut Option<bool>,
}

/// The `plot.geom` map: per-geom default styles.
fn parse_geom(geom: &mut GeomThemePart, map: &mut Map, palette: &Palette) -> Result<()> {
    if let Some(v) = map.take("point")? {
        let path = "plot.geom.point";
        let mut m = Map::track(path, v)?;
        let point = geom.point.get_or_insert_with(Default::default);
        if let Some(s) = take_opt_pt(&mut m, "size", path)? {
            point.size_pt = Some(s);
        }
        match m.take_resettable("shape")? {
            value::Taken::Absent => {}
            value::Taken::Reset => point.shape = Some(None),
            value::Taken::Value(s) => {
                point.shape = Some(Some(std::sync::Arc::from(value::as_str(
                    s,
                    "plot.geom.point.shape",
                )?)));
            }
        }
        if let Some(c) = take_geom_color(&mut m, "fill", palette, path)? {
            point.fill = Some(c);
        }
        if let Some(c) = take_geom_color(&mut m, "stroke", palette, path)? {
            point.stroke = Some(c);
        }
        if let Some(s) = take_opt_pt(&mut m, "stroke_width", path)? {
            point.stroke_width_pt = Some(s);
        }
        m.finish()?;
    }
    for key in ["line", "segment", "bspline"] {
        if let Some(v) = map.take(key)? {
            let path = format!("plot.geom.{key}");
            let mut m = Map::track(&path, v)?;
            let defaults = match key {
                "line" => geom.line.get_or_insert_with(Default::default),
                "segment" => geom.segment.get_or_insert_with(Default::default),
                _ => geom.bspline.get_or_insert_with(Default::default),
            };
            parse_line_defaults(defaults, &mut m, palette, &path)?;
        }
    }
    for key in [
        "polygon",
        "rect",
        "ellipse",
        "wedge",
        "ribbon",
        "ribbon_bspline",
    ] {
        if let Some(v) = map.take(key)? {
            let path = format!("plot.geom.{key}");
            let mut m = Map::track(&path, v)?;
            let defaults = match key {
                "polygon" => geom.polygon.get_or_insert_with(Default::default),
                "rect" => geom.rect.get_or_insert_with(Default::default),
                "ellipse" => geom.ellipse.get_or_insert_with(Default::default),
                "wedge" => geom.wedge.get_or_insert_with(Default::default),
                "ribbon" => geom.ribbon.get_or_insert_with(Default::default),
                _ => geom.ribbon_bspline.get_or_insert_with(Default::default),
            };
            parse_shape_defaults(defaults, &mut m, palette, &path)?;
        }
    }
    if let Some(v) = map.take("text")? {
        let path = "plot.geom.text";
        let mut m = Map::track(path, v)?;
        let defaults = geom.text.get_or_insert_with(Default::default);
        if let Some(s) = take_opt_pt(&mut m, "size", path)? {
            defaults.size_pt = Some(s);
        }
        if let Some(x) = take_opt_num(&mut m, "anchor_x", path)? {
            defaults.anchor_x = Some(x);
        }
        if let Some(y) = take_opt_num(&mut m, "anchor_y", path)? {
            defaults.anchor_y = Some(y);
        }
        let mut fields = TextGeomFields {
            weight: &mut defaults.weight,
            fill: &mut defaults.fill,
            bg_fill: Some(&mut defaults.bg_fill),
            bg_stroke: Some(&mut defaults.bg_stroke),
            bg_linewidth_pt: Some(&mut defaults.bg_linewidth_pt),
            tracking: &mut defaults.tracking,
            underline: &mut defaults.underline,
            strikethrough: &mut defaults.strikethrough,
            text_stroke: &mut defaults.text_stroke,
            text_linewidth_pt: &mut defaults.text_linewidth_pt,
            markdown: &mut defaults.markdown,
        };
        parse_text_geom_fields(&mut m, palette, path, &mut fields)?;
        m.finish()?;
    }
    if let Some(v) = map.take("text_path")? {
        let path = "plot.geom.text_path";
        let mut m = Map::track(path, v)?;
        let defaults = geom.text_path.get_or_insert_with(Default::default);
        if let Some(s) = take_opt_pt(&mut m, "size", path)? {
            defaults.size_pt = Some(s);
        }
        if let Some(x) = take_opt_num(&mut m, "anchor_x", path)? {
            defaults.anchor_x = Some(x);
        }
        if let Some(y) = take_opt_num(&mut m, "anchor_y", path)? {
            defaults.anchor_y = Some(y);
        }
        let mut fields = TextGeomFields {
            weight: &mut defaults.weight,
            fill: &mut defaults.fill,
            bg_fill: None,
            bg_stroke: None,
            bg_linewidth_pt: None,
            tracking: &mut defaults.tracking,
            underline: &mut defaults.underline,
            strikethrough: &mut defaults.strikethrough,
            text_stroke: &mut defaults.text_stroke,
            text_linewidth_pt: &mut defaults.text_linewidth_pt,
            markdown: &mut defaults.markdown,
        };
        parse_text_geom_fields(&mut m, palette, path, &mut fields)?;
        m.finish()?;
    }
    if let Some(v) = map.take("text_fit")? {
        let path = "plot.geom.text_fit";
        let mut m = Map::track(path, v)?;
        let defaults = geom.text_fit.get_or_insert_with(Default::default);
        if let Some(s) = take_opt_pt(&mut m, "min_font", path)? {
            defaults.min_font_pt = Some(s);
        }
        if let Some(s) = take_opt_pt(&mut m, "max_font", path)? {
            defaults.max_font_pt = Some(s);
        }
        let mut fields = TextGeomFields {
            weight: &mut defaults.weight,
            fill: &mut defaults.fill,
            bg_fill: Some(&mut defaults.bg_fill),
            bg_stroke: Some(&mut defaults.bg_stroke),
            bg_linewidth_pt: Some(&mut defaults.bg_linewidth_pt),
            tracking: &mut defaults.tracking,
            underline: &mut defaults.underline,
            strikethrough: &mut defaults.strikethrough,
            text_stroke: &mut defaults.text_stroke,
            text_linewidth_pt: &mut defaults.text_linewidth_pt,
            markdown: &mut defaults.markdown,
        };
        parse_text_geom_fields(&mut m, palette, path, &mut fields)?;
        m.finish()?;
    }
    if let Some(v) = map.take("image")? {
        let path = "plot.geom.image";
        let mut m = Map::track(path, v)?;
        let defaults = geom.image.get_or_insert_with(Default::default);
        if let Some(x) = take_opt_num(&mut m, "anchor_x", path)? {
            defaults.anchor_x = Some(x);
        }
        if let Some(y) = take_opt_num(&mut m, "anchor_y", path)? {
            defaults.anchor_y = Some(y);
        }
        if let Some(v) = m.take("fit")? {
            defaults.fit = Some(scalar::parse_fit(v, "plot.geom.image.fit")?);
        }
        if let Some(v) = m.take("sampling")? {
            defaults.sampling = Some(scalar::parse_sampling(v, "plot.geom.image.sampling")?);
        }
        if let Some(o) = take_opt_num(&mut m, "opacity", path)? {
            if let Some(v) = o {
                if !(0.0..=1.0).contains(&v) {
                    return Err(ThemeYamlError::at(
                        format!("{path}.opacity"),
                        "opacity must be in 0..=1",
                    ));
                }
            }
            defaults.opacity = Some(o);
        }
        m.finish()?;
    }
    if let Some(o) = take_opt_pt(map, "marker_outline", "plot.geom")? {
        geom.marker_outline_pt = Some(o);
    }
    map.finish()?;
    Ok(())
}
