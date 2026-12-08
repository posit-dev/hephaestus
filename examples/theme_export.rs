//! A built-in theme exported as YAML, for visual review of the
//! exporter's canonical layout against `docs/theme-yaml.md` and
//! `tests/fixtures/theme_default.yaml`.
//!
//! ```sh
//! cargo run --example theme_export --features theme-yaml            # default theme
//! cargo run --example theme_export --features theme-yaml -- bw      # any variant
//! cargo run --example theme_export --features theme-yaml -- dark out.yaml
//! ```
//!
//! With no second argument the file lands at
//! `examples/theme_<variant>.yaml`.

use hephaestus::plot::theme::{export_theme, Theme};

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
    let path = args
        .next()
        .unwrap_or_else(|| format!("examples/theme_{variant}.yaml"));
    std::fs::write(&path, export_theme(&theme)).expect("write theme YAML");
    println!("wrote {path}");
}
