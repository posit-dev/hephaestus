//! The loader's error type.

use std::fmt;

/// A failure to load a theme YAML file. Carries the dotted key path
/// where the problem was found (empty at the document root) beside a
/// human-readable message.
#[derive(Debug, Clone, PartialEq)]
pub struct ThemeYamlError {
    /// Dotted key path where the error occurred, e.g.
    /// `plot.axis.x.bottom.title`.
    pub path: String,
    /// What went wrong.
    pub message: String,
}

impl ThemeYamlError {
    /// Construct an error at `path` with `message`.
    pub(crate) fn at(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            message: message.into(),
        }
    }

    /// Prefix the path with a leading key, for errors propagated up
    /// through an `extends` chain.
    pub(crate) fn prefixed(mut self, key: &str) -> Self {
        self.path = if self.path.is_empty() {
            key.to_string()
        } else {
            format!("{key}: {}", self.path)
        };
        self
    }
}

impl fmt::Display for ThemeYamlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.path.is_empty() {
            write!(f, "{}", self.message)
        } else {
            write!(f, "{}: {}", self.path, self.message)
        }
    }
}

impl std::error::Error for ThemeYamlError {}

/// The loader's result type.
pub(crate) type Result<T> = std::result::Result<T, ThemeYamlError>;
