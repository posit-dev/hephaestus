//! Thin wrappers over `serde_yaml::Value`: a key-tracking map that
//! reports unknown keys with a suggestion, and scalar accessors that
//! attach the key path to every error.

use serde_yaml::{Mapping, Value};

use super::error::{Result, ThemeYamlError};

/// A YAML mapping with usage tracking. Each key the parser reads is
/// marked taken; [`Self::finish`] reports any key it never asked for
/// as an unknown-key error, suggesting the nearest known key.
pub(crate) struct Map<'a> {
    path: String,
    inner: &'a Mapping,
    taken: Vec<String>,
}

impl<'a> Map<'a> {
    /// Wrap `value` as a tracked map at `path`. YAML `null` and
    /// non-mapping values are errors.
    pub(crate) fn track(path: &str, value: &'a Value) -> Result<Self> {
        match value {
            Value::Null => Err(ThemeYamlError::at(
                path,
                "null is not meaningful here — omit the key instead",
            )),
            Value::Mapping(inner) => Ok(Self {
                path: path.to_string(),
                inner,
                taken: Vec::new(),
            }),
            _ => Err(ThemeYamlError::at(path, "expected a map")),
        }
    }

    /// The child path for `key` under this map.
    pub(crate) fn at(&self, key: &str) -> String {
        if self.path.is_empty() {
            key.to_string()
        } else {
            format!("{}.{}", self.path, key)
        }
    }

    /// Take `key`'s value, marking the key as known. A present `null`
    /// is an error — omission already says "no opinion".
    pub(crate) fn take(&mut self, key: &str) -> Result<Option<&'a Value>> {
        if !self.taken.iter().any(|k| k == key) {
            self.taken.push(key.to_string());
        }
        match self.inner.get(Value::from(key)) {
            None => Ok(None),
            Some(Value::Null) => Err(ThemeYamlError::at(
                self.at(key),
                "null is not meaningful here — omit the key instead",
            )),
            Some(v) => Ok(Some(v)),
        }
    }

    /// Take `key`'s value as a tri-state: absent, a present `null`
    /// (clear the field), or a value. For fields where `null` is a
    /// meaningful reset; everything else uses [`Self::take`].
    pub(crate) fn take_resettable(&mut self, key: &str) -> Result<Taken<'a>> {
        if !self.taken.iter().any(|k| k == key) {
            self.taken.push(key.to_string());
        }
        match self.inner.get(Value::from(key)) {
            None => Ok(Taken::Absent),
            Some(Value::Null) => Ok(Taken::Reset),
            Some(v) => Ok(Taken::Value(v)),
        }
    }

    /// Take `key` as a boolean.
    pub(crate) fn take_bool(&mut self, key: &str) -> Result<Option<bool>> {
        match self.take(key)? {
            None => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(*b)),
            Some(_) => Err(ThemeYamlError::at(self.at(key), "expected true or false")),
        }
    }

    /// Take `key` as a string.
    pub(crate) fn take_str(&mut self, key: &str) -> Result<Option<&'a str>> {
        match self.take(key)? {
            None => Ok(None),
            Some(v) => Ok(Some(as_str(v, &self.at(key))?)),
        }
    }

    /// Report any key never taken as unknown, suggesting the nearest
    /// known one. Open-ended maps (palette `named`, rich-text
    /// selectors) don't call this.
    pub(crate) fn finish(&self) -> Result<()> {
        for (k, _) in self.inner {
            let Some(key) = k.as_str() else {
                return Err(ThemeYamlError::at(
                    &self.path,
                    format!("non-string key {k:?}"),
                ));
            };
            if !self.taken.iter().any(|t| t == key) {
                let suggestion = nearest(key, self.taken.iter().map(String::as_str));
                let mut message = format!("unknown key `{key}`");
                if let Some(s) = suggestion {
                    message.push_str(&format!(" — did you mean `{s}`?"));
                }
                return Err(ThemeYamlError::at(&self.path, message));
            }
        }
        Ok(())
    }
}

/// The tri-state of a resettable field read by [`Map::take_resettable`].
pub(crate) enum Taken<'a> {
    /// The key is absent — no opinion.
    Absent,
    /// `key: null` — clear the field, even where the base sets it.
    Reset,
    /// `key: <value>`.
    Value(&'a Value),
}

/// `value` as a string.
pub(crate) fn as_str<'a>(value: &'a Value, path: &str) -> Result<&'a str> {
    match value {
        Value::Null => Err(ThemeYamlError::at(
            path,
            "null is not meaningful here — omit the key instead",
        )),
        Value::String(s) => Ok(s),
        _ => Err(ThemeYamlError::at(path, "expected a string")),
    }
}

/// `value` as a number.
pub(crate) fn as_f64(value: &Value, path: &str) -> Result<f64> {
    match value {
        Value::Number(n) => {
            let v = n.as_f64().unwrap_or(f64::NAN);
            if !v.is_finite() {
                return Err(ThemeYamlError::at(path, "expected a finite number"));
            }
            Ok(v)
        }
        _ => Err(ThemeYamlError::at(path, "expected a number")),
    }
}

/// `value` as a boolean.
pub(crate) fn as_bool(value: &Value, path: &str) -> Result<bool> {
    match value {
        Value::Bool(b) => Ok(*b),
        _ => Err(ThemeYamlError::at(path, "expected true or false")),
    }
}

/// The known key nearest to `key` by edit distance, when close enough
/// to be a plausible typo.
pub(crate) fn nearest<'a>(key: &str, known: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let mut best: Option<(&str, usize)> = None;
    for k in known {
        let d = levenshtein(key, k);
        let close = d <= 2 || (key.len() > 4 && d <= 3);
        if close && best.is_none_or(|(_, bd)| d < bd) {
            best = Some((k, d));
        }
    }
    best.map(|(k, _)| k)
}

/// Classic two-row Levenshtein distance.
fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            cur[j + 1] = (prev[j] + usize::from(ca != cb))
                .min(prev[j + 1] + 1)
                .min(cur[j] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}
