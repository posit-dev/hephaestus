//! YAML theme loader — parses a hand-authorable theme file into a
//! [`Theme`], per `docs/theme-yaml.md`.
//!
//! A file deserializes as a sparse overlay: omission means "no
//! opinion", `blank` hides a slot (or a whole subtree), `field: null`
//! clears a field the base sets (`none` is the color spelling of the
//! same reset). Loading merges the file over a base —
//! `Theme::default()` when the file has no `extends` key, a built-in
//! variant or another file when it does — baking the cascade in as it
//! goes, since the base is right there. A file declaring
//! `complete: true` merges over [`Theme::null`] instead: nothing is
//! inherited from a built-in variant, and anything the file leaves
//! unset resolves against the format's documented constants at draw
//! time.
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
pub use export::{export_theme, export_theme_diff};
pub use registry::ThemeRegistry;

use element::{merge_slot, Resettable};
use error::Result;
use value::Map;

use super::{
    AxisTheme, Element, GeomTheme, LegendTheme, Length, LineElement, Palette, PalettePart, PerAxis,
    PerChannel, PlotTheme, Sided, Theme, ThemeColor,
};

/// The `api_version` value this build reads. Optional in a document —
/// the loader enforces it when present and errors on anything else,
/// so a format change fails with a clear message rather than a later
/// unknown-key error. The exporter always emits it.
pub const API_VERSION: &str = "hep/v1";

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

/// Parse a theme YAML document into a [`Theme`]. `extends:` file
/// paths resolve relative to the current working directory — use
/// [`load_theme_file`] when the source lives on disk.
pub fn load_theme(source: &str) -> std::result::Result<Theme, ThemeYamlError> {
    load_source(source, None).map(|(theme, _)| theme)
}

/// [`load_theme`], also returning the document's [`ThemeYamlMeta`].
pub fn load_theme_with_meta(
    source: &str,
) -> std::result::Result<(Theme, ThemeYamlMeta), ThemeYamlError> {
    load_source(source, None)
}

/// [`load_theme`] with a host registry: `extends: "@name"` resolves
/// through `resolver`, which returns the named theme's
/// [`ThemeSource`]. A registry theme may itself extend built-ins,
/// paths (resolved against the source's own base directory) or
/// further `@name`s; a cycle through names is a load error.
pub fn load_theme_with_resolver(
    source: &str,
    resolver: impl Fn(&str) -> Option<ThemeSource>,
) -> std::result::Result<Theme, ThemeYamlError> {
    load_source(source, Some(&resolver)).map(|(theme, _)| theme)
}

/// Parse a document, collecting the outermost document's metadata.
fn load_source(
    source: &str,
    resolver: Option<Resolver>,
) -> std::result::Result<(Theme, ThemeYamlMeta), ThemeYamlError> {
    let root: Value =
        serde_yaml::from_str(source).map_err(|e| ThemeYamlError::at("", e.to_string()))?;
    let mut stack = Vec::new();
    let mut names = Vec::new();
    let mut meta = ThemeYamlMeta::default();
    let theme = load_value(
        &root,
        Path::new("."),
        &mut stack,
        &mut names,
        resolver,
        Some(&mut meta),
    )?;
    Ok((theme, meta))
}

/// Read and parse a theme YAML file. `extends:` paths resolve
/// relative to the file's own directory, recursively; a cycle is a
/// load error.
pub fn load_theme_file(path: impl AsRef<Path>) -> std::result::Result<Theme, ThemeYamlError> {
    load_file_full(path.as_ref(), None).map(|(theme, _)| theme)
}

/// [`load_theme_file`], also returning the document's
/// [`ThemeYamlMeta`].
pub fn load_theme_file_with_meta(
    path: impl AsRef<Path>,
) -> std::result::Result<(Theme, ThemeYamlMeta), ThemeYamlError> {
    load_file_full(path.as_ref(), None)
}

/// [`load_theme_file`] with a host registry for `extends: "@name"`,
/// exactly as [`load_theme_with_resolver`].
pub fn load_theme_file_with_resolver(
    path: impl AsRef<Path>,
    resolver: impl Fn(&str) -> Option<ThemeSource>,
) -> std::result::Result<Theme, ThemeYamlError> {
    load_file_full(path.as_ref(), Some(&resolver)).map(|(theme, _)| theme)
}

/// Read, canonicalize and load one file, collecting its metadata.
fn load_file_full(
    path: &Path,
    resolver: Option<Resolver>,
) -> std::result::Result<(Theme, ThemeYamlMeta), ThemeYamlError> {
    let canonical = std::fs::canonicalize(path)
        .map_err(|e| ThemeYamlError::at("", format!("cannot read {}: {e}", path.display())))?;
    let mut stack = Vec::new();
    let mut names = Vec::new();
    let mut meta = ThemeYamlMeta::default();
    let theme = load_file(
        &canonical,
        &mut stack,
        &mut names,
        resolver,
        Some(&mut meta),
    )?;
    Ok((theme, meta))
}

/// Load one canonical file, guarding against `extends` cycles.
fn load_file(
    path: &Path,
    stack: &mut Vec<PathBuf>,
    names: &mut Vec<String>,
    resolver: Option<Resolver>,
    meta: Option<&mut ThemeYamlMeta>,
) -> Result<Theme> {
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

/// Parse one document: resolve the base theme, collect the inert
/// metadata keys (kept only for the outermost document), then apply
/// every section the file sets.
fn load_value(
    root: &Value,
    dir: &Path,
    stack: &mut Vec<PathBuf>,
    names: &mut Vec<String>,
    resolver: Option<Resolver>,
    mut meta: Option<&mut ThemeYamlMeta>,
) -> Result<Theme> {
    let mut map = Map::track("", root)?;
    // The format header is validated before anything else: a file
    // from a newer format may give `extends` different semantics too.
    if let Some(v) = map.take("api_version")? {
        let s = value::as_str(v, "api_version")?;
        if s != API_VERSION {
            return Err(ThemeYamlError::at(
                "api_version",
                format!("unsupported api_version `{s}` — this build reads `{API_VERSION}`"),
            ));
        }
    }
    let complete = map.take_bool("complete")?.unwrap_or(false);
    let mut theme = resolve_base(&mut map, dir, stack, names, resolver, complete)?;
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
    apply_sections(&mut theme, &mut map)?;
    Ok(theme)
}

/// Apply every theme section the file sets.
fn apply_sections(theme: &mut Theme, map: &mut Map) -> Result<()> {
    apply_palette(theme, map)?;
    let palette = theme.palette.clone();

    if let Some(v) = map.take("text")? {
        let sparse = parse_required_map(v, &palette, "text", element::parse_text_element)?;
        theme.text = element::apply_sparse(sparse, &theme.text);
    }
    if let Some(v) = map.take("line")? {
        let sparse = parse_required_map(v, &palette, "line", element::parse_line_element)?;
        theme.line = element::apply_sparse(sparse, &theme.line);
    }
    if let Some(v) = map.take("rect")? {
        let sparse = parse_required_map(v, &palette, "rect", element::parse_rect_element)?;
        theme.rect = element::apply_sparse(sparse, &theme.rect);
    }
    if let Some(v) = map.take("title")? {
        merge_slot(
            &mut theme.title,
            v,
            &palette,
            "title",
            element::parse_text_element,
        )?;
    }
    if let Some(v) = map.take("subtitle")? {
        merge_slot(
            &mut theme.subtitle,
            v,
            &palette,
            "subtitle",
            element::parse_text_element,
        )?;
    }
    if let Some(v) = map.take("caption")? {
        merge_slot(
            &mut theme.caption,
            v,
            &palette,
            "caption",
            element::parse_text_element,
        )?;
    }
    if let Some(v) = map.take("text_align_to")? {
        theme.text_align_to = scalar::parse_align_to(v, "text_align_to")?;
    }
    if let Some(v) = map.take("background")? {
        merge_slot(
            &mut theme.background,
            v,
            &palette,
            "background",
            element::parse_rect_element,
        )?;
    }
    if let Some(v) = map.take("margin")? {
        theme.margin = scalar::parse_margin_part(v, "margin")?.collapse(theme.margin);
    }
    if let Some(v) = map.take("padding")? {
        theme.padding = scalar::parse_margin_part(v, "padding")?.collapse(theme.padding);
    }
    if let Some(s) = map.take_str("locale")? {
        theme.locale = crate::scales::Locale::from(s.to_string());
    }
    if let Some(v) = map.take("rich_text")? {
        rich::parse_rich_text(theme, v, &palette)?;
    }
    if let Some(v) = map.take("plot")? {
        parse_plot(&mut theme.plot, v, &palette)?;
    }
    if let Some(v) = map.take("table")? {
        table::parse_table(&mut theme.table, v, &palette)?;
    }
    map.finish()?;
    Ok(())
}

/// Parse a value that must be a map (the root elements are not
/// element slots, so `blank` is not meaningful on them).
fn parse_required_map<T: element::Resettable>(
    value: &Value,
    palette: &Palette,
    path: &str,
    parse: impl Fn(&mut Map, &Palette, &str) -> Result<element::Sparse<T>>,
) -> Result<element::Sparse<T>> {
    let mut map = Map::track(path, value)?;
    parse(&mut map, palette, path)
}

/// The base theme a file merges over: with no `extends` key,
/// `Theme::default()` — or `Theme::null()` when the file declares
/// `complete: true` — a built-in variant by name, a host-registry
/// theme by `@name`, or another file by path.
fn resolve_base(
    map: &mut Map,
    dir: &Path,
    stack: &mut Vec<PathBuf>,
    names: &mut Vec<String>,
    resolver: Option<Resolver>,
    complete: bool,
) -> Result<Theme> {
    let Some(extends) = map.take("extends")? else {
        // A complete theme merges over the null theme: nothing is
        // inherited from a built-in variant, and unset fields resolve
        // against the format's documented constants at draw time.
        return Ok(if complete {
            Theme::null()
        } else {
            Theme::default()
        });
    };
    if complete {
        return Err(ThemeYamlError::at(
            "complete",
            "`complete: true` forbids `extends` — a complete theme consults no base",
        ));
    }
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
        return Ok(build());
    }
    if let Some(at) = name.strip_prefix('@') {
        return load_resolved(at, dir, stack, names, resolver)
            .map_err(|e| e.prefixed(&format!("extends @{at}")));
    }
    let path = dir.join(name);
    let canonical = std::fs::canonicalize(&path).map_err(|e| {
        ThemeYamlError::at("extends", format!("cannot read {}: {e}", path.display()))
    })?;
    load_file(&canonical, stack, names, resolver, None)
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
) -> Result<Theme> {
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

/// Parse the `palette` block and apply it to the theme's palette:
/// anchors individually, `named` per entry with self-reference
/// substitution and cycle detection.
fn apply_palette(theme: &mut Theme, map: &mut Map) -> Result<()> {
    let Some(v) = map.take("palette")? else {
        return Ok(());
    };
    let mut pmap = Map::track("palette", v)?;
    let base = theme.palette.clone();
    let mut part = PalettePart::default();
    if let Some(c) = pmap.take("paper")? {
        part.paper = Some(scalar::parse_concrete_color(c, "palette.paper")?);
    }
    if let Some(c) = pmap.take("ink")? {
        part.ink = Some(scalar::parse_concrete_color(c, "palette.ink")?);
    }
    if let Some(c) = pmap.take("accent")? {
        part.accent = Some(scalar::parse_concrete_color(c, "palette.accent")?);
    }

    // Collect the named definitions as raw values first, so they can
    // be validated against the *merged* map rather than the base.
    if let Some(named) = pmap.take("named")? {
        let Value::Mapping(entries) = named else {
            return Err(ThemeYamlError::at("palette.named", "expected a map"));
        };
        // The effective named map after this block: base entries,
        // overridden and removed per the file, plus its additions.
        // Definitions are validated against this map, so an entry may
        // reference a sibling defined in the same file.
        let mut effective = base.named.clone();
        let mut raw: Vec<(String, Option<&Value>)> = Vec::with_capacity(entries.len());
        for (k, def) in entries {
            let name = k
                .as_str()
                .ok_or_else(|| ThemeYamlError::at("palette.named", "non-string color name"))?;
            if matches!(def, Value::Null) {
                return Err(ThemeYamlError::at(
                    format!("palette.named.{name}"),
                    "null is not meaningful here — use `none` to remove an inherited entry",
                ));
            }
            let remove = matches!(def, Value::String(s) if s == "none");
            if remove {
                effective.remove(name);
                raw.push((name.to_string(), None));
            } else {
                // A placeholder so sibling references validate; the
                // definition itself is substituted below.
                effective.insert(name.to_string(), ThemeColor::Ink);
                raw.push((name.to_string(), Some(def)));
            }
        }
        let validation_palette = Palette {
            named: effective.clone(),
            ..base.clone()
        };
        for (name, def) in raw {
            let path = format!("palette.named.{name}");
            let Some(def) = def else {
                part.named.insert(name.clone(), None);
                continue;
            };
            let mut color = scalar::parse_color(def, &validation_palette, &path)?;
            // A self-reference reads the inherited definition, one
            // level deep: substitute it before the entry replaces it.
            if references_name(&color, &name) {
                let Some(base_def) = base.named.get(&name) else {
                    return Err(ThemeYamlError::at(
                        path,
                        format!("`{name}` references itself but has no inherited definition"),
                    ));
                };
                substitute_self_reference(&mut color, &name, base_def);
            }
            effective.insert(name.clone(), color.clone());
            part.named.insert(name.clone(), Some(color));
        }
        check_reference_cycles(&effective)?;
    }
    // `named`'s own keys are color names — open-ended — but the
    // palette map itself is closed.
    pmap.finish()?;
    part.apply(&mut theme.palette);
    Ok(())
}

/// True when `color` references `name`, directly or through a mix /
/// alpha.
fn references_name(color: &ThemeColor, name: &str) -> bool {
    match color {
        ThemeColor::Named(n) => n == name,
        ThemeColor::Mix(a, b, _, _) => references_name(a, name) || references_name(b, name),
        ThemeColor::Alpha(inner, _) => references_name(inner, name),
        _ => false,
    }
}

/// Replace every `Named(name)` in `color` with `base_def` — the
/// self-reference rule: an override naming the entry it replaces
/// reads the inherited definition.
fn substitute_self_reference(color: &mut ThemeColor, name: &str, base_def: &ThemeColor) {
    match color {
        ThemeColor::Named(n) if n == name => *color = base_def.clone(),
        ThemeColor::Mix(a, b, _, _) => {
            substitute_self_reference(a, name, base_def);
            substitute_self_reference(b, name, base_def);
        }
        ThemeColor::Alpha(inner, _) => substitute_self_reference(inner, name, base_def),
        _ => {}
    }
}

/// Error on a reference cycle through the merged named map — the
/// runtime would silently fall back to `ink`, where a hand-authored
/// file should fail fast.
fn check_reference_cycles(named: &std::collections::BTreeMap<String, ThemeColor>) -> Result<()> {
    fn visit(
        name: &str,
        named: &std::collections::BTreeMap<String, ThemeColor>,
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
            visit(&r, named, stack)?;
        }
        stack.pop();
        Ok(())
    }
    for name in named.keys() {
        visit(name, named, &mut Vec::new())?;
    }
    Ok(())
}

// ─── Plot section ──────────────────────────────────────────────────

/// Blank every element slot of an axis theme — non-element fields
/// (lengths, locations) are inert once nothing draws.
fn blank_axis_slots(axis: &mut AxisTheme) {
    axis.title = Element::Blank;
    axis.text = Element::Blank;
    axis.line = Element::Blank;
    axis.ticks = Element::Blank;
    axis.ticks_minor = Element::Blank;
}

/// Blank every element slot a legend carries.
fn blank_legend(legend: &mut LegendTheme) {
    legend.background = Element::Blank;
    legend.title = Element::Blank;
    blank_axis_slots(&mut legend.axis);
    legend.key.frame = Element::Blank;
    legend.bar.frame = Element::Blank;
}

/// Blank a `PerAxis`. Only the leaf layers are blanked: the internal
/// per-field cascade lets a `Blank` anywhere in the chain veto the
/// whole slot, so blanking the parent layers would silence a deeper
/// `Set` written as an exemption — `axis: { blank: true, x: { bottom:
/// { title: … } } }` must leave the bottom title drawable. With every
/// leaf blank, resolution stops there and the parent layers never
/// read.
fn blank_per_axis(axis: &mut PerAxis) {
    for row in &mut axis.by_channel_side {
        for cell in row {
            blank_axis_slots(cell);
        }
    }
}

/// Blank a `PerChannel` — the leaf (`by_channel`) level only, for
/// the same reason as [`blank_per_axis`].
fn blank_per_channel<T>(channel: &mut PerChannel<T>) {
    channel.by_channel = [Element::Blank, Element::Blank];
}

/// Blank a `Sided` — the leaf (`by_channel_side`) level only, for
/// the same reason as [`blank_per_axis`].
fn blank_sided<T>(sided: &mut Sided<T>) {
    sided.by_channel_side = [
        [Element::Blank, Element::Blank],
        [Element::Blank, Element::Blank],
    ];
}

/// Blank every element slot in the plot sub-theme.
fn blank_plot(plot: &mut PlotTheme) {
    plot.panel_background = Element::Blank;
    plot.panel_border = Element::Blank;
    blank_per_channel(&mut plot.panel_grid_major);
    blank_per_channel(&mut plot.panel_grid_minor);
    blank_per_axis(&mut plot.axis);
    blank_legend(&mut plot.legend);
    blank_sided(&mut plot.strip_background);
    blank_sided(&mut plot.strip_text);
}

/// The `plot` section: panel chrome, axes, legends, strips and geom
/// defaults.
fn parse_plot(plot: &mut PlotTheme, value: &Value, palette: &Palette) -> Result<()> {
    if matches!(value, Value::String(s) if s == "blank") {
        blank_plot(plot);
        return Ok(());
    }
    let mut map = Map::track("plot", value)?;
    if map.take_bool("blank")? == Some(true) {
        blank_plot(plot);
    }
    if let Some(v) = map.take("panel")? {
        parse_panel(plot, v, palette)?;
    }
    if let Some(v) = map.take("axis")? {
        parse_per_axis(&mut plot.axis, v, palette, "plot.axis")?;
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
            // A variant merges over the theme's own legend, so it
            // only states its differences.
            let mut legend = plot.legend.clone();
            if matches!(variant, Value::String(s) if s == "blank") {
                blank_legend(&mut legend);
            } else {
                let mut vmap = Map::track(&path, variant)?;
                parse_legend_fields(&mut legend, &mut vmap, palette, &path)?;
                vmap.finish()?;
            }
            plot.legend_variants.insert(name.to_string(), legend);
        }
    }
    if let Some(v) = map.take("strip")? {
        parse_strip(plot, v, palette)?;
    }
    if let Some(v) = map.take("geom")? {
        let mut geom_map = Map::track("plot.geom", v)?;
        parse_geom(&mut plot.geom, &mut geom_map, palette)?;
    }
    map.finish()?;
    Ok(())
}

/// The `plot.panel` group: background, border and the two grid
/// levels.
fn parse_panel(plot: &mut PlotTheme, value: &Value, palette: &Palette) -> Result<()> {
    if matches!(value, Value::String(s) if s == "blank") {
        plot.panel_background = Element::Blank;
        plot.panel_border = Element::Blank;
        blank_per_channel(&mut plot.panel_grid_major);
        blank_per_channel(&mut plot.panel_grid_minor);
        return Ok(());
    }
    let mut map = Map::track("plot.panel", value)?;
    if map.take_bool("blank")? == Some(true) {
        plot.panel_background = Element::Blank;
        plot.panel_border = Element::Blank;
        blank_per_channel(&mut plot.panel_grid_major);
        blank_per_channel(&mut plot.panel_grid_minor);
    }
    if let Some(v) = map.take("background")? {
        merge_slot(
            &mut plot.panel_background,
            v,
            palette,
            "plot.panel.background",
            element::parse_rect_element,
        )?;
    }
    if let Some(v) = map.take("border")? {
        merge_slot(
            &mut plot.panel_border,
            v,
            palette,
            "plot.panel.border",
            element::parse_rect_element,
        )?;
    }
    if let Some(v) = map.take("grid")? {
        if matches!(v, Value::String(s) if s == "blank") {
            blank_per_channel(&mut plot.panel_grid_major);
            blank_per_channel(&mut plot.panel_grid_minor);
        } else {
            let mut grid = Map::track("plot.panel.grid", v)?;
            if let Some(major) = grid.take("major")? {
                parse_per_channel(
                    &mut plot.panel_grid_major,
                    major,
                    palette,
                    "plot.panel.grid.major",
                )?;
            }
            if let Some(minor) = grid.take("minor")? {
                parse_per_channel(
                    &mut plot.panel_grid_minor,
                    minor,
                    palette,
                    "plot.panel.grid.minor",
                )?;
            }
            grid.finish()?;
        }
    }
    map.finish()?;
    Ok(())
}

/// A `PerChannel` container — `{ all, x, y }` with `theta` / `radius`
/// aliases — over line-element slots.
fn parse_per_channel(
    channel: &mut PerChannel<LineElement>,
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
        merge_slot(
            &mut channel.all,
            v,
            palette,
            &format!("{path}.all"),
            element::parse_line_element,
        )?;
    }
    for (key, ch) in [("x", 0usize), ("y", 1), ("theta", 0), ("radius", 1)] {
        if let Some(v) = map.take(key)? {
            merge_slot(
                &mut channel.by_channel[ch],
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
fn parse_sided<T: Resettable>(
    sided: &mut Sided<T>,
    value: &Value,
    palette: &Palette,
    path: &str,
    parse: impl Fn(&mut Map, &Palette, &str) -> Result<element::Sparse<T>> + Copy,
) -> Result<()> {
    if matches!(value, Value::String(s) if s == "blank") {
        blank_sided(sided);
        return Ok(());
    }
    let mut map = Map::track(path, value)?;
    if map.take_bool("blank")? == Some(true) {
        blank_sided(sided);
    }
    if let Some(v) = map.take("all")? {
        merge_slot(
            sided_slot_all(sided),
            v,
            palette,
            &format!("{path}.all"),
            parse,
        )?;
    }
    // Channel groups: `x` takes top / bottom, `y` takes left / right.
    for (key, ch, sides) in [
        ("x", 0usize, ["bottom", "top"]),
        ("theta", 0, ["bottom", "top"]),
        ("y", 1, ["left", "right"]),
        ("radius", 1, ["left", "right"]),
    ] {
        if let Some(v) = map.take(key)? {
            let cpath = format!("{path}.{key}");
            let mut channel_map = Map::track(&cpath, v)?;
            for (side_idx, side_name) in sides.iter().enumerate() {
                if let Some(sv) = channel_map.take(side_name)? {
                    merge_slot(
                        &mut sided.by_channel_side[ch][side_idx],
                        sv,
                        palette,
                        &format!("{cpath}.{side_name}"),
                        parse,
                    )?;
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
            merge_slot(
                &mut sided.by_channel_side[ch][side_idx],
                v,
                palette,
                &format!("{path}.{key}"),
                parse,
            )?;
        }
    }
    map.finish()?;
    Ok(())
}

/// Borrow a `Sided`'s `all` slot.
fn sided_slot_all<T>(sided: &mut Sided<T>) -> &mut Element<T> {
    &mut sided.all
}

/// A `PerAxis` cascade — `all`, `x` / `y` (with `theta` / `radius`
/// aliases) and per-side nesting under them, with `blank` /
/// `blank: true` blanking the whole axis subtree.
fn parse_per_axis(
    per_axis: &mut PerAxis,
    value: &Value,
    palette: &Palette,
    path: &str,
) -> Result<()> {
    if matches!(value, Value::String(s) if s == "blank") {
        blank_per_axis(per_axis);
        return Ok(());
    }
    let mut map = Map::track(path, value)?;
    if map.take_bool("blank")? == Some(true) {
        blank_per_axis(per_axis);
    }
    if let Some(v) = map.take("all")? {
        parse_axis_value(&mut per_axis.all, v, palette, &format!("{path}.all"))?;
    }
    for (key, ch, sides) in [
        ("x", 0usize, ["bottom", "top"]),
        ("theta", 0, ["bottom", "top"]),
        ("y", 1, ["left", "right"]),
        ("radius", 1, ["left", "right"]),
    ] {
        if let Some(v) = map.take(key)? {
            let cpath = format!("{path}.{key}");
            if matches!(v, Value::String(s) if s == "blank") {
                for cell in &mut per_axis.by_channel_side[ch] {
                    blank_axis_slots(cell);
                }
                continue;
            }
            let mut channel_map = Map::track(&cpath, v)?;
            if channel_map.take_bool("blank")? == Some(true) {
                // Leaves only — a `Blank` at the channel layer would
                // veto a sibling side's exemption (see
                // `blank_per_axis`).
                for cell in &mut per_axis.by_channel_side[ch] {
                    blank_axis_slots(cell);
                }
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
    Ok(())
}

/// An axis theme value: `blank` hides its element slots, a map merges
/// per field.
fn parse_axis_value(
    axis: &mut AxisTheme,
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
    axis: &mut AxisTheme,
    map: &mut Map,
    palette: &Palette,
    path: &str,
) -> Result<()> {
    if let Some(v) = map.take("title")? {
        merge_slot(
            &mut axis.title,
            v,
            palette,
            &format!("{path}.title"),
            element::parse_text_element,
        )?;
    }
    if let Some(v) = map.take("text")? {
        merge_slot(
            &mut axis.text,
            v,
            palette,
            &format!("{path}.text"),
            element::parse_text_element,
        )?;
    }
    if let Some(v) = map.take("line")? {
        merge_slot(
            &mut axis.line,
            v,
            palette,
            &format!("{path}.line"),
            element::parse_line_element,
        )?;
    }
    if let Some(v) = map.take("ticks")? {
        merge_slot(
            &mut axis.ticks,
            v,
            palette,
            &format!("{path}.ticks"),
            element::parse_line_element,
        )?;
    }
    if let Some(v) = map.take("ticks_minor")? {
        merge_slot(
            &mut axis.ticks_minor,
            v,
            palette,
            &format!("{path}.ticks_minor"),
            element::parse_line_element,
        )?;
    }
    for (key, slot) in [
        ("tick_length", &mut axis.tick_length),
        ("tick_length_minor", &mut axis.tick_length_minor),
        ("tick_gap", &mut axis.tick_gap),
        ("title_gap", &mut axis.title_gap),
    ] {
        match map.take_resettable(key)? {
            value::Taken::Absent => {}
            value::Taken::Reset => *slot = None,
            value::Taken::Value(v) => {
                *slot = Some(scalar::parse_length(v, &format!("{path}.{key}"))?)
            }
        }
    }
    for (key, slot) in [
        ("title_location", &mut axis.title_location),
        ("label_location", &mut axis.label_location),
    ] {
        match map.take_resettable(key)? {
            value::Taken::Absent => {}
            value::Taken::Reset => *slot = None,
            value::Taken::Value(v) => {
                *slot = Some(scalar::parse_title_location(v, &format!("{path}.{key}"))?)
            }
        }
    }
    Ok(())
}

/// The `plot.legend` map on the theme's own legend — `spacing` and
/// `gap` land on the `PlotTheme`, everything else on `LegendTheme`.
fn parse_legend(plot: &mut PlotTheme, value: &Value, palette: &Palette, path: &str) -> Result<()> {
    if matches!(value, Value::String(s) if s == "blank") {
        blank_legend(&mut plot.legend);
        return Ok(());
    }
    let mut map = Map::track(path, value)?;
    if map.take_bool("blank")? == Some(true) {
        blank_legend(&mut plot.legend);
    }
    if let Some(v) = map.take("spacing")? {
        plot.legend_spacing = scalar::parse_length(v, &format!("{path}.spacing"))?;
    }
    if let Some(v) = map.take("gap")? {
        plot.legend_gap = scalar::parse_length(v, &format!("{path}.gap"))?;
    }
    parse_legend_fields(&mut plot.legend, &mut map, palette, path)?;
    map.finish()?;
    Ok(())
}

/// The `LegendTheme` field keys of a legend map.
fn parse_legend_fields(
    legend: &mut LegendTheme,
    map: &mut Map,
    palette: &Palette,
    path: &str,
) -> Result<()> {
    if let Some(v) = map.take("background")? {
        merge_slot(
            &mut legend.background,
            v,
            palette,
            &format!("{path}.background"),
            element::parse_rect_element,
        )?;
    }
    if let Some(v) = map.take("title")? {
        merge_slot(
            &mut legend.title,
            v,
            palette,
            &format!("{path}.title"),
            element::parse_text_element,
        )?;
    }
    // `text` is sugar for the key labels — the shared axis theme's
    // `text` slot.
    if let Some(v) = map.take("text")? {
        merge_slot(
            &mut legend.axis.text,
            v,
            palette,
            &format!("{path}.text"),
            element::parse_text_element,
        )?;
    }
    if let Some(v) = map.take("margin")? {
        legend.margin = element::parse_margin_over(legend.margin, v, &format!("{path}.margin"))?;
    }
    if let Some(v) = map.take("padding")? {
        legend.padding = element::parse_margin_over(legend.padding, v, &format!("{path}.padding"))?;
    }
    if let Some(v) = map.take("direction")? {
        legend.direction = scalar::parse_direction(v, &format!("{path}.direction"))?;
    }
    if let Some(v) = map.take("axis")? {
        parse_axis_value(&mut legend.axis, v, palette, &format!("{path}.axis"))?;
    }
    if let Some(v) = map.take("key")? {
        let kpath = format!("{path}.key");
        if matches!(v, Value::String(s) if s == "blank") {
            legend.key.frame = Element::Blank;
        } else {
            let mut key = Map::track(&kpath, v)?;
            if let Some(f) = key.take("frame")? {
                merge_slot(
                    &mut legend.key.frame,
                    f,
                    palette,
                    &format!("{kpath}.frame"),
                    element::parse_rect_element,
                )?;
            }
            if let Some(w) = take_opt_length(&mut key, "width", &kpath)? {
                legend.key.width = w;
            }
            if let Some(h) = take_opt_length(&mut key, "height", &kpath)? {
                legend.key.height = h;
            }
            if let Some(s) = key.take("spacing")? {
                legend.key.spacing = scalar::parse_length(s, &format!("{kpath}.spacing"))?;
            }
            key.finish()?;
        }
    }
    if let Some(v) = map.take("bar")? {
        let bpath = format!("{path}.bar");
        if matches!(v, Value::String(s) if s == "blank") {
            legend.bar.frame = Element::Blank;
        } else {
            let mut bar = Map::track(&bpath, v)?;
            if let Some(l) = take_opt_length(&mut bar, "length", &bpath)? {
                legend.bar.length = l;
            }
            if let Some(w) = take_opt_length(&mut bar, "width", &bpath)? {
                legend.bar.width = w;
            }
            if let Some(f) = bar.take("frame")? {
                merge_slot(
                    &mut legend.bar.frame,
                    f,
                    palette,
                    &format!("{bpath}.frame"),
                    element::parse_rect_element,
                )?;
            }
            bar.finish()?;
        }
    }
    Ok(())
}

/// The `plot.strip` group: background, text and padding.
fn parse_strip(plot: &mut PlotTheme, value: &Value, palette: &Palette) -> Result<()> {
    if matches!(value, Value::String(s) if s == "blank") {
        blank_sided(&mut plot.strip_background);
        blank_sided(&mut plot.strip_text);
        return Ok(());
    }
    let mut map = Map::track("plot.strip", value)?;
    if map.take_bool("blank")? == Some(true) {
        blank_sided(&mut plot.strip_background);
        blank_sided(&mut plot.strip_text);
    }
    if let Some(v) = map.take("background")? {
        parse_sided(
            &mut plot.strip_background,
            v,
            palette,
            "plot.strip.background",
            element::parse_rect_element,
        )?;
    }
    if let Some(v) = map.take("text")? {
        parse_sided(
            &mut plot.strip_text,
            v,
            palette,
            "plot.strip.text",
            element::parse_text_element,
        )?;
    }
    if let Some(v) = map.take("padding")? {
        plot.strip_padding =
            element::parse_margin_over(plot.strip_padding, v, "plot.strip.padding")?;
    }
    map.finish()?;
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
    defaults: &mut super::LineDefaults,
    map: &mut Map,
    palette: &Palette,
    path: &str,
) -> Result<()> {
    if let Some(c) = take_geom_color(map, "stroke", palette, path)? {
        defaults.stroke = c;
    }
    if let Some(w) = take_opt_pt(map, "width", path)? {
        defaults.linewidth_pt = w;
    }
    if let Some(v) = map.take("cap")? {
        defaults.cap = scalar::parse_cap(v, &format!("{path}.cap"))?;
    }
    if let Some(v) = map.take("join")? {
        defaults.join = scalar::parse_join(v, &format!("{path}.join"))?;
    }
    map.finish()?;
    Ok(())
}

/// Fill + stroke geom defaults (`polygon`, `rect`, `ellipse`,
/// `wedge`, `ribbon`, `ribbon_bspline`).
fn parse_shape_defaults(
    defaults: &mut super::ShapeDefaults,
    map: &mut Map,
    palette: &Palette,
    path: &str,
) -> Result<()> {
    if let Some(c) = take_geom_color(map, "fill", palette, path)? {
        defaults.fill = c;
    }
    if let Some(c) = take_geom_color(map, "stroke", palette, path)? {
        defaults.stroke = c;
    }
    if let Some(w) = take_opt_pt(map, "width", path)? {
        defaults.linewidth_pt = w;
    }
    if let Some(v) = map.take("cap")? {
        defaults.cap = scalar::parse_cap(v, &format!("{path}.cap"))?;
    }
    if let Some(v) = map.take("join")? {
        defaults.join = scalar::parse_join(v, &format!("{path}.join"))?;
    }
    map.finish()?;
    Ok(())
}

/// The fields `TextDefaults` and `TextFitDefaults` share.
fn parse_text_geom_fields(
    map: &mut Map,
    palette: &Palette,
    path: &str,
    fields: &mut TextGeomFields,
) -> Result<()> {
    if let Some(w) = take_opt_weight(map, "weight", path)? {
        *fields.weight = w;
    }
    if let Some(c) = take_geom_color(map, "fill", palette, path)? {
        *fields.fill = c;
    }
    if let Some(c) = take_geom_color(map, "bg_fill", palette, path)? {
        *fields.bg_fill = c;
    }
    if let Some(c) = take_geom_color(map, "bg_stroke", palette, path)? {
        *fields.bg_stroke = c;
    }
    if let Some(w) = take_opt_pt(map, "bg_linewidth", path)? {
        *fields.bg_linewidth_pt = w;
    }
    if let Some(v) = map.take("tracking")? {
        *fields.tracking = value::as_f64(v, &format!("{path}.tracking"))?;
    }
    if let Some(v) = map.take("underline")? {
        *fields.underline = scalar::parse_bool(v, &format!("{path}.underline"))?;
    }
    if let Some(v) = map.take("strikethrough")? {
        *fields.strikethrough = scalar::parse_bool(v, &format!("{path}.strikethrough"))?;
    }
    if let Some(c) = take_geom_color(map, "text_stroke", palette, path)? {
        *fields.text_stroke = c;
    }
    if let Some(w) = take_opt_pt(map, "text_linewidth", path)? {
        *fields.text_linewidth_pt = w;
    }
    if let Some(v) = map.take("markdown")? {
        *fields.markdown = scalar::parse_bool(v, &format!("{path}.markdown"))?;
    }
    Ok(())
}

/// Mutable views onto the fields `TextDefaults` and `TextFitDefaults`
/// share, so one parser covers both.
struct TextGeomFields<'a> {
    weight: &'a mut Option<u16>,
    fill: &'a mut Option<ThemeColor>,
    bg_fill: &'a mut Option<ThemeColor>,
    bg_stroke: &'a mut Option<ThemeColor>,
    bg_linewidth_pt: &'a mut Option<f64>,
    tracking: &'a mut f64,
    underline: &'a mut bool,
    strikethrough: &'a mut bool,
    text_stroke: &'a mut Option<ThemeColor>,
    text_linewidth_pt: &'a mut Option<f64>,
    markdown: &'a mut bool,
}

/// The `plot.geom` map: per-geom default styles.
fn parse_geom(geom: &mut GeomTheme, map: &mut Map, palette: &Palette) -> Result<()> {
    if let Some(v) = map.take("point")? {
        let path = "plot.geom.point";
        let mut m = Map::track(path, v)?;
        if let Some(s) = take_opt_pt(&mut m, "size", path)? {
            geom.point.size_pt = s;
        }
        match m.take_resettable("shape")? {
            value::Taken::Absent => {}
            value::Taken::Reset => geom.point.shape = None,
            value::Taken::Value(s) => {
                geom.point.shape = Some(std::sync::Arc::from(value::as_str(
                    s,
                    "plot.geom.point.shape",
                )?));
            }
        }
        if let Some(c) = take_geom_color(&mut m, "fill", palette, path)? {
            geom.point.fill = c;
        }
        if let Some(c) = take_geom_color(&mut m, "stroke", palette, path)? {
            geom.point.stroke = c;
        }
        if let Some(s) = take_opt_pt(&mut m, "stroke_width", path)? {
            geom.point.stroke_width_pt = s;
        }
        m.finish()?;
    }
    for (key, defaults) in [
        ("line", &mut geom.line),
        ("segment", &mut geom.segment),
        ("bspline", &mut geom.bspline),
    ] {
        if let Some(v) = map.take(key)? {
            let path = format!("plot.geom.{key}");
            let mut m = Map::track(&path, v)?;
            parse_line_defaults(defaults, &mut m, palette, &path)?;
        }
    }
    for (key, defaults) in [
        ("polygon", &mut geom.polygon),
        ("rect", &mut geom.rect),
        ("ellipse", &mut geom.ellipse),
        ("wedge", &mut geom.wedge),
        ("ribbon", &mut geom.ribbon),
        ("ribbon_bspline", &mut geom.ribbon_bspline),
    ] {
        if let Some(v) = map.take(key)? {
            let path = format!("plot.geom.{key}");
            let mut m = Map::track(&path, v)?;
            parse_shape_defaults(defaults, &mut m, palette, &path)?;
        }
    }
    for (key, defaults) in [("text", &mut geom.text), ("text_path", &mut geom.text_path)] {
        if let Some(v) = map.take(key)? {
            let path = format!("plot.geom.{key}");
            let mut m = Map::track(&path, v)?;
            if let Some(s) = take_opt_pt(&mut m, "size", &path)? {
                defaults.size_pt = s;
            }
            if let Some(x) = take_opt_num(&mut m, "anchor_x", &path)? {
                defaults.anchor_x = x;
            }
            if let Some(y) = take_opt_num(&mut m, "anchor_y", &path)? {
                defaults.anchor_y = y;
            }
            let mut fields = TextGeomFields {
                weight: &mut defaults.weight,
                fill: &mut defaults.fill,
                bg_fill: &mut defaults.bg_fill,
                bg_stroke: &mut defaults.bg_stroke,
                bg_linewidth_pt: &mut defaults.bg_linewidth_pt,
                tracking: &mut defaults.tracking,
                underline: &mut defaults.underline,
                strikethrough: &mut defaults.strikethrough,
                text_stroke: &mut defaults.text_stroke,
                text_linewidth_pt: &mut defaults.text_linewidth_pt,
                markdown: &mut defaults.markdown,
            };
            parse_text_geom_fields(&mut m, palette, &path, &mut fields)?;
            m.finish()?;
        }
    }
    if let Some(v) = map.take("text_fit")? {
        let path = "plot.geom.text_fit";
        let mut m = Map::track(path, v)?;
        let defaults = &mut geom.text_fit;
        if let Some(s) = take_opt_pt(&mut m, "min_font", path)? {
            defaults.min_font_pt = s;
        }
        if let Some(s) = take_opt_pt(&mut m, "max_font", path)? {
            defaults.max_font_pt = s;
        }
        let mut fields = TextGeomFields {
            weight: &mut defaults.weight,
            fill: &mut defaults.fill,
            bg_fill: &mut defaults.bg_fill,
            bg_stroke: &mut defaults.bg_stroke,
            bg_linewidth_pt: &mut defaults.bg_linewidth_pt,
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
        let defaults = &mut geom.image;
        if let Some(x) = take_opt_num(&mut m, "anchor_x", path)? {
            defaults.anchor_x = x;
        }
        if let Some(y) = take_opt_num(&mut m, "anchor_y", path)? {
            defaults.anchor_y = y;
        }
        if let Some(v) = m.take("fit")? {
            defaults.fit = scalar::parse_fit(v, "plot.geom.image.fit")?;
        }
        if let Some(v) = m.take("sampling")? {
            defaults.sampling = scalar::parse_sampling(v, "plot.geom.image.sampling")?;
        }
        if let Some(o) = take_opt_num(&mut m, "opacity", path)? {
            defaults.opacity = o;
        }
        m.finish()?;
    }
    if let Some(o) = take_opt_pt(map, "marker_outline", "plot.geom")? {
        geom.marker_outline_pt = o;
    }
    map.finish()?;
    Ok(())
}
