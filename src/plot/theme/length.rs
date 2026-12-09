//! [`Length`] — a numeric measurement that's an absolute pt value, a
//! relative multiplier against a parent's resolved length, or a
//! multiplier against a root element's resolved value (a
//! [`LengthAnchor`], read from the [`LengthAnchors`] in scope) — the
//! four-sided [`Margin`] container over it, and [`MarginPart`], the
//! sparse per-side override sparse theme layers carry.
//!
//! All live in [`crate::style_vocab`] so the text layer can resolve
//! relative sizes without depending on the plot layer; this module
//! re-exports them under their theme-facing path.

pub use crate::style_vocab::{pt, rel, Length, LengthAnchor, LengthAnchors, Margin, MarginPart};
