//! A built-in theme exported as YAML, for visual review of the
//! exporter's canonical layout against `docs/theme-yaml.md` and
//! `tests/fixtures/theme_default.yaml`.
//!
//! ```sh
//! cargo run --example theme_export --features theme-yaml            # rewrite the fixture
//! cargo run --example theme_export --features theme-yaml -- bw      # any variant
//! cargo run --example theme_export --features theme-yaml -- dark out.yaml
//! ```
//!
//! With no second argument the default theme regenerates
//! `tests/fixtures/theme_default.yaml` (with its header comment);
//! with one the file lands at the given path, or at
//! `examples/theme_<variant>.yaml`.

use hephaestus::plot::theme::{export_theme, Theme};

/// The fixture's pinned header, restored on every regeneration.
const FIXTURE_HEADER: &str = "\
# Theme::default() — mirrors ggplot2's theme_gray(), serialized by
# `export_theme` (see examples/theme_export.rs).
#
# Fixture for tests/theme_yaml.rs: a complete document — loading it
# over the null theme must reproduce `Theme::default()` exactly.
# Mirrors the serialization in docs/theme-yaml.md; regenerate with
# `cargo run --example theme_export --features theme-yaml`.

";

fn main() {
    let mut args = std::env::args().skip(1);
    let (variant, theme) = match args.next().as_deref() {
        None | Some("default") => ("default", Theme::default()),
        Some("dark") => ("dark", Theme::dark()),
        Some("minimal") => ("minimal", Theme::minimal()),
        Some("classic") => ("classic", Theme::classic()),
        Some("bw") => ("bw", Theme::bw()),
        Some("void") => ("void", Theme::void()),
        Some(other) => {
            eprintln!("unknown variant `{other}` (default, dark, minimal, classic, bw, void)");
            std::process::exit(2);
        }
    };
    let explicit = args.next();
    let path = explicit.clone().unwrap_or_else(|| {
        if variant == "default" {
            "tests/fixtures/theme_default.yaml".to_string()
        } else {
            format!("examples/theme_{variant}.yaml")
        }
    });
    let body = export_theme(&theme);
    let out = if variant == "default" && explicit.is_none() {
        format!("{FIXTURE_HEADER}{body}")
    } else {
        body
    };
    std::fs::write(&path, out).expect("write theme YAML");
    println!("wrote {path}");
}
