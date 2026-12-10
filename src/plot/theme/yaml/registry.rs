//! A folder of drop-in theme files as a host registry: scan a
//! directory, index the themes by the `name:` key each file gives
//! itself, and resolve `extends: "@name"` references against it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_yaml::Value;

use super::error::{Result, ThemeYamlError};
use super::{ThemeSource, ThemeYamlMeta};

/// A directory of theme files, indexed by the `name:` key inside
/// each file — the folder a user drops themes into and other
/// documents reference by name.
///
/// Construction is a snapshot: files added or edited afterwards are
/// picked up by another [`ThemeRegistry::load_dir`]. Files the scan
/// cannot read, or whose YAML doesn't parse, are skipped silently
/// here — their error surfaces when a document actually extends
/// them, prefixed like any other `extends` failure.
#[derive(Debug)]
pub struct ThemeRegistry {
    dir: PathBuf,
    entries: BTreeMap<String, RegistryEntry>,
}

/// One registered theme: its parsed metadata and source text, ready
/// to hand to the loader.
#[derive(Debug)]
struct RegistryEntry {
    meta: ThemeYamlMeta,
    source: String,
    path: PathBuf,
}

impl ThemeRegistry {
    /// Scan `dir` for theme files (`*.yaml` / `*.yml`, one level) and
    /// index them by their `name:` keys. A file without a `name:` is
    /// not registered — the key, not the filename, is a theme's
    /// identity here.
    ///
    /// Registration is strict about the names that would be
    /// unreachable: a name colliding with a built-in variant
    /// (`default`, `dark`, …) or starting with `@` is an error, as is
    /// a duplicate name — each names the offending files.
    pub fn load_dir(dir: impl AsRef<Path>) -> std::result::Result<ThemeRegistry, ThemeYamlError> {
        let dir = dir.as_ref();
        let mut files: Vec<PathBuf> = Vec::new();
        let read = std::fs::read_dir(dir).map_err(|e| {
            ThemeYamlError::at("registry", format!("cannot read {}: {e}", dir.display()))
        })?;
        for entry in read {
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            let is_theme = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e == "yaml" || e == "yml");
            if path.is_file() && is_theme {
                files.push(path);
            }
        }
        files.sort();

        let mut entries: BTreeMap<String, RegistryEntry> = BTreeMap::new();
        let mut origins: BTreeMap<String, PathBuf> = BTreeMap::new();
        for path in files {
            let Ok(source) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Ok(root) = serde_yaml::from_str::<Value>(&source) else {
                continue;
            };
            let meta =
                super::read_meta(&root).map_err(|e| e.prefixed(&format!("{}", path.display())))?;
            let Some(name) = meta.name.clone() else {
                continue;
            };
            if name.starts_with('@') {
                return Err(ThemeYamlError::at(
                    "registry",
                    format!(
                        "{}: theme name `{name}` starts with `@` — the sigil belongs to \
                         `extends`, so the theme would be unreachable",
                        path.display()
                    ),
                ));
            }
            if matches!(
                name.as_str(),
                "default" | "dark" | "minimal" | "classic" | "bw" | "void"
            ) {
                return Err(ThemeYamlError::at(
                    "registry",
                    format!(
                        "{}: theme name `{name}` collides with a built-in variant, which \
                         `extends` matches first — the theme would be unreachable",
                        path.display()
                    ),
                ));
            }
            if let Some(first) = origins.get(&name) {
                return Err(ThemeYamlError::at(
                    "registry",
                    format!(
                        "duplicate theme name `{name}`: {} and {}",
                        first.display(),
                        path.display()
                    ),
                ));
            }
            origins.insert(name.clone(), path.clone());
            entries.insert(name, RegistryEntry { meta, source, path });
        }
        Ok(ThemeRegistry {
            dir: dir.to_path_buf(),
            entries,
        })
    }

    /// The registered themes, sorted by name — `(name, metadata,
    /// path)` triples, the listing a theme picker displays.
    pub fn entries(&self) -> impl Iterator<Item = (&str, &ThemeYamlMeta, &Path)> {
        self.entries
            .iter()
            .map(|(name, entry)| (name.as_str(), &entry.meta, entry.path.as_path()))
    }

    /// The resolver for [`super::load_theme_with_resolver`]: maps a
    /// registered name to its source, with the registry folder as the
    /// base directory for the theme's own path-relative `extends`.
    pub fn resolver(&self) -> impl Fn(&str) -> Option<ThemeSource> + '_ {
        let dir = self.dir.clone();
        move |name: &str| {
            self.entries
                .get(name)
                .map(|entry| ThemeSource::new(entry.source.clone(), dir.clone()))
        }
    }

    /// Load the document registered under `name`. Registry documents
    /// may extend built-ins, paths (resolved against the registry
    /// folder) or other registered names; a cycle is a load error.
    /// The result is a theme or a part per the document's own kind —
    /// see [`super::LoadedTheme`].
    pub fn load(&self, name: &str) -> Result<super::LoadedTheme> {
        let Some(entry) = self.entries.get(name) else {
            return Err(ThemeYamlError::at(
                "registry",
                format!("unknown theme `{name}` — the registry holds no such entry"),
            ));
        };
        let root: Value = serde_yaml::from_str(&entry.source)
            .map_err(|e| ThemeYamlError::at(format!("registry.{name}"), e.to_string()))?;
        let mut stack = Vec::new();
        // Seed the name stack with this entry, so a theme extending
        // itself by name reports the cycle.
        let mut names = vec![name.to_string()];
        super::load_value(
            &root,
            &self.dir,
            &mut stack,
            &mut names,
            Some(&self.resolver()),
            None,
        )
        .map(super::Inner::into_loaded)
        // Name the file the failing document came from — the registry
        // indexed it, the caller may never have seen it.
        .map_err(|e| e.prefixed(&format!("{}", entry.path.display())))
    }

    /// [`ThemeRegistry::load`], requiring a theme-kind document.
    pub fn load_theme(&self, name: &str) -> Result<super::Theme> {
        match self.load(name)? {
            super::LoadedTheme::Theme(theme) => Ok(theme),
            super::LoadedTheme::Part(_) => Err(ThemeYamlError::at(
                "registry",
                format!("`{name}` is a theme part, not a complete theme"),
            )),
        }
    }

    /// [`ThemeRegistry::load`], requiring a part-kind document.
    pub fn load_part(&self, name: &str) -> Result<super::ThemePart> {
        match self.load(name)? {
            super::LoadedTheme::Part(part) => Ok(part),
            super::LoadedTheme::Theme(_) => Err(ThemeYamlError::at(
                "registry",
                format!("`{name}` is a complete theme, not a theme part"),
            )),
        }
    }
}
