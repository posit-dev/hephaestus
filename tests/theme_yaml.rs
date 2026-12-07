//! Tests for the YAML theme loader (`theme-yaml` feature).
#![cfg(feature = "theme-yaml")]

use hephaestus::plot::theme::{
    load_theme, load_theme_file, Element, HAlign, Length, Theme, ThemeColor,
};

/// The serialized `Theme::default()` from `docs/theme-yaml.md` must
/// load back to exactly the default theme. The one adjustment is the
/// accent anchor: the file spells it `#3373d9`, an 8-bit quantization
/// of the default's `rgb(0.20, 0.45, 0.85)`.
#[test]
fn default_theme_fixture_round_trips() {
    let loaded = load_theme_file("tests/fixtures/theme_default.yaml").unwrap();
    let mut expected = Theme::default();
    expected.palette.accent = hephaestus::color::Color::from_rgba8(0x33, 0x73, 0xd9, 255);
    assert_eq!(loaded, expected);
}

/// The doc's worked example: an `extends: minimal` file with a
/// palette addition, element overrides, a blanked grid channel and a
/// table rule.
#[test]
fn worked_example_loads() {
    let source = r##"
extends: minimal

palette:
  accent: "#d55e00"
  named:
    brand: "#e53e3e"
    grid: mix(paper, ink, 0.08)

text:
  font: { family: "Source Sans 3" }
  size: 10pt

title:
  font: { weight: 700 }
  size: 1.4x

plot:
  panel:
    grid:
      major:
        x: blank                 # hide vertical majors only
  axis:
    x:
      bottom: { title: blank }
  legend:
    title: { font: { weight: 600 } }
  geom:
    point: { stroke: accent, size: 2.5 }
    line: { width: 1.5pt }

table:
  rules:
    body:
      frame:
        sides:
          bottom: { width: 1.5pt, color: ink }
"##;
    let theme = load_theme(source).unwrap();

    // Palette anchors and named entries merge over `minimal`'s.
    assert_eq!(
        theme.palette.accent,
        hephaestus::color::Color::from_rgba8(0xd5, 0x5e, 0x00, 255)
    );
    assert_eq!(
        theme.palette.named.get("brand"),
        Some(&ThemeColor::Fixed(hephaestus::color::Color::from_rgba8(
            0xe5, 0x3e, 0x3e, 255
        )))
    );
    // The base's ramp survives the addition.
    assert!(theme.palette.named.contains_key("panel"));

    // Root text: family and size set, color inherited from minimal.
    assert_eq!(theme.text.size_pt, Some(Length::Abs(10.0)));
    assert!(theme.text.color.is_some());

    // Vertical majors blanked, horizontal majors untouched.
    assert!(theme.plot.panel_grid_major.by_channel[0].is_blank());
    assert!(theme.plot.panel_grid_major.by_channel[1].is_inherit());

    // The bottom axis title is blanked; the top axis's is not.
    assert!(theme.plot.axis.by_channel_side[0][0].title.is_blank());
    assert!(theme.plot.axis.by_channel_side[0][1].title.is_inherit());

    // Geom defaults.
    assert_eq!(theme.plot.geom.point.stroke, Some(ThemeColor::Accent));
    assert_eq!(theme.plot.geom.point.size_pt, 2.5);
    assert_eq!(theme.plot.geom.line.linewidth_pt, 1.5);

    // The table frame picked up its bottom side.
    let frame = theme.table.rules.body.frame.as_set().unwrap();
    assert_eq!(frame.border_widths_pt.unwrap()[2], Some(Length::Abs(1.5)));
}

/// Length arithmetic constant-folds, and bare numbers read as pt.
#[test]
fn length_arithmetic_folds() {
    let theme = load_theme("text: { size: 0.5 * 11pt }").unwrap();
    assert_eq!(theme.text.size_pt, Some(Length::Abs(5.5)));

    let theme = load_theme("text: { size: (4pt + 1pt) / 2 }").unwrap();
    assert_eq!(theme.text.size_pt, Some(Length::Abs(2.5)));

    let theme = load_theme("title: { size: 1.2x }").unwrap();
    let Element::Set(title) = theme.title else {
        panic!("title should be Set");
    };
    assert_eq!(title.size_pt, Some(Length::Rel(1.2)));
}

/// Margin shorthand: scalar, list, `inherit` entries and the
/// `any` map key.
#[test]
fn margin_shorthands() {
    let theme = load_theme("padding: [0, 0, inherit, 0]").unwrap();
    // Base padding is 5.5pt on every side; the inherit keeps bottom.
    assert_eq!(theme.padding.resolve(0.0), (0.0, 0.0, 5.5, 0.0));

    let theme = load_theme("padding: { any: 5pt, bottom: 11pt }").unwrap();
    assert_eq!(theme.padding.resolve(0.0), (5.0, 5.0, 11.0, 5.0));

    // A single scalar sets all four sides.
    let theme = load_theme("padding: 2pt").unwrap();
    assert_eq!(theme.padding.resolve(0.0), (2.0, 2.0, 2.0, 2.0));
}

/// A named palette definition that references its own name reads the
/// inherited definition, one level deep.
#[test]
fn palette_self_reference_reads_the_base() {
    let theme = load_theme("palette: { named: { panel: \"mix(panel, ink, 0.5)\" } }").unwrap();
    // Base `panel` is mix(Paper, Ink, 0.08); the override darkens it.
    let expected = ThemeColor::mix(
        ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, 0.08),
        ThemeColor::Ink,
        0.5,
    );
    assert_eq!(theme.palette.named.get("panel"), Some(&expected));
}

/// `named: { panel: none }` removes an inherited entry; references
/// to it fall back to ink at resolve time.
#[test]
fn palette_named_none_removes() {
    let theme = load_theme("palette: { named: { panel: none } }").unwrap();
    assert!(!theme.palette.named.contains_key("panel"));
    // A removed name resolves to ink rather than erroring at draw.
    let resolved = ThemeColor::named("panel").resolve(&theme.palette);
    assert_eq!(resolved, theme.palette.ink);
}

/// Mutual references between two named entries are load errors, not
/// silent ink fallbacks.
#[test]
fn palette_reference_cycle_is_an_error() {
    let err = load_theme("palette: { named: { a: named(b), b: named(a) } }").unwrap_err();
    assert!(err.message.contains("cycle"), "{}", err.message);
}

/// A self-reference with no inherited definition is a load error.
#[test]
fn palette_self_reference_without_base_is_an_error() {
    let err = load_theme("palette: { named: { brand: \"mix(brand, ink, 0.5)\" } }").unwrap_err();
    assert!(
        err.message.contains("no inherited definition"),
        "{}",
        err.message
    );
}

/// Unknown keys are errors, with a suggestion when a known key is
/// close.
#[test]
fn unknown_key_errors_with_suggestion() {
    let err = load_theme("plot: { panle: {} }").unwrap_err();
    assert!(
        err.message.contains("unknown key `panle`"),
        "{}",
        err.message
    );
    assert!(
        err.message.contains("did you mean `panel`"),
        "{}",
        err.message
    );
}

/// YAML `null` is an error everywhere — omission already says "no
/// opinion".
#[test]
fn null_is_an_error() {
    let err = load_theme("title: ~").unwrap_err();
    assert!(err.message.contains("null"), "{}", err.message);
}

/// An unknown color name — not an anchor, not a palette entry, not a
/// CSS keyword — fails at load rather than falling back to ink.
#[test]
fn unknown_color_name_is_an_error() {
    let err = load_theme("text: { color: brnad }").unwrap_err();
    assert!(
        err.message.contains("unknown color `brnad`"),
        "{}",
        err.message
    );
}

/// A CSS keyword resolves to a fixed color.
#[test]
fn css_keyword_colors() {
    let theme = load_theme("text: { color: dodgerblue }").unwrap();
    assert_eq!(
        theme.text.color,
        Some(ThemeColor::Fixed(hephaestus::color::Color::from_rgba8(
            30, 144, 255, 255
        )))
    );
}

/// Subtree blanking with an exemption: `blank: true` on the axis
/// container blanks every axis element, and a `Set` deeper down wins
/// for the slot it names.
#[test]
fn subtree_blank_with_exemption() {
    let theme = load_theme(
        r#"
plot:
  axis:
    blank: true
    x:
      bottom: { title: { size: 1x } }
"#,
    )
    .unwrap();
    // The bottom title survives: resolved against the root cascade.
    let bottom = theme.resolved_axis(0, 0);
    let title = bottom.title.expect("bottom title should draw");
    assert_eq!(title.size_pt, Some(Length::Rel(1.0)));
    // Everything else is hidden.
    assert!(theme.resolved_axis(0, 1).title.is_none());
    assert!(theme.resolved_axis(0, 0).ticks.is_none());
    assert!(theme.resolved_axis(1, 0).text.is_none());
}

/// `extends` chains resolve through files: a child merges over its
/// parent, and a cycle is a load error.
#[test]
fn extends_files_and_cycles() {
    let dir = std::env::temp_dir().join(format!("heph-theme-yaml-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    let base = dir.join("base.yaml");
    let child = dir.join("child.yaml");
    let cycle_a = dir.join("cycle_a.yaml");
    let cycle_b = dir.join("cycle_b.yaml");

    std::fs::write(
        &base,
        "text: { size: 13pt }\npalette: { accent: \"#ff0000\" }\n",
    )
    .unwrap();
    std::fs::write(&child, "extends: base.yaml\ntitle: { align: end }\n").unwrap();
    std::fs::write(&cycle_a, "extends: cycle_b.yaml\n").unwrap();
    std::fs::write(&cycle_b, "extends: cycle_a.yaml\n").unwrap();

    let theme = load_theme_file(&child).unwrap();
    assert_eq!(theme.text.size_pt, Some(Length::Abs(13.0)));
    assert_eq!(
        theme.palette.accent,
        hephaestus::color::Color::from_rgba8(255, 0, 0, 255)
    );
    let Element::Set(title) = theme.title else {
        panic!("title should be Set");
    };
    assert_eq!(title.align, Some(HAlign::End));

    let err = load_theme_file(&cycle_a).unwrap_err();
    assert!(err.message.contains("cycle"), "{}", err.message);

    std::fs::remove_dir_all(&dir).ok();
}

/// Built-in variants are `extends` targets by name.
#[test]
fn extends_builtin_variant() {
    let theme = load_theme("extends: dark\ntext: { size: 9pt }").unwrap();
    let dark = Theme::dark();
    assert_eq!(theme.palette, dark.palette);
    assert_eq!(theme.text.size_pt, Some(Length::Abs(9.0)));
    // An untouched field matches the variant.
    assert_eq!(theme.plot.legend.key.height, dark.plot.legend.key.height);
}

/// A rich-text sheet overlays the default selectors per field and
/// removes them with `none`.
#[test]
fn rich_text_overlay_and_removal() {
    let theme = load_theme(
        r##"
rich_text:
  selectors:
    strong: { weight: 800 }
    code:
      background: panel
    h1: none
    .warning: { color: "#b91c1c" }
"##,
    )
    .unwrap();
    let sheet = &theme.rich_text;
    // Overlay: weight wins, nothing else about `strong` changes (its
    // base entry only sets weight, so the merged entry is weight 800).
    assert_eq!(sheet.get("strong").unwrap().weight, Some(800));
    // `code`'s background is replaced; its size survives the overlay.
    let code = sheet.get("code").unwrap();
    assert_eq!(code.background, Some(ThemeColor::named("panel")));
    assert!(code.size.is_some());
    // `none` removes a base selector.
    assert!(sheet.get("h1").is_none());
    // Custom classes land verbatim.
    assert!(sheet.get(".warning").is_some());
}

/// `base: empty` starts from a blank sheet.
#[test]
fn rich_text_base_empty() {
    let theme =
        load_theme("rich_text: { base: empty, selectors: { em: { italic: true } } }").unwrap();
    assert_eq!(theme.rich_text.len(), 1);
    assert_eq!(theme.rich_text.get("em").unwrap().italic, Some(true));
}

/// Rich lengths take all four units, and a partial margin shorthand
/// inherits its unset sides from the base entry.
#[test]
fn rich_text_lengths_and_partial_margins() {
    let theme = load_theme(
        r##"
rich_text:
  selectors:
    paragraph:
      margin: { bottom: 2rem }
    sup:
      size: 0.6em
"##,
    )
    .unwrap();
    use hephaestus::text::rich::length::LengthSpec;
    let paragraph = theme.rich_text.get("paragraph").unwrap();
    let margin = paragraph.margin.unwrap();
    // Base paragraph margin is [0, 0, 1rem, 0]; only bottom changed.
    assert_eq!(margin.bottom, LengthSpec::Rem(2.0));
    assert_eq!(margin.top, LengthSpec::Pt(0.0));
    assert_eq!(
        theme.rich_text.get("sup").unwrap().size,
        Some(LengthSpec::Em(0.6))
    );
}

// ─── Export (Theme → YAML) ─────────────────────────────────────────

/// Quantize the palette anchors to their 8-bit hex spellings — the
/// one lossy step in an export round trip (hex is the only concrete
/// color the grammar has).
fn quantize_anchors(theme: &mut Theme) {
    let byte = |x: f32| (x.clamp(0.0, 1.0) * 255.0).round() as u8;
    let quantize = |c: hephaestus::color::Color| {
        let [r, g, b, a] = c.components;
        hephaestus::color::Color::from_rgba8(byte(r), byte(g), byte(b), byte(a))
    };
    theme.palette.paper = quantize(theme.palette.paper);
    theme.palette.ink = quantize(theme.palette.ink);
    theme.palette.accent = quantize(theme.palette.accent);
}

/// A full export of every built-in variant loads back to the same
/// theme (anchors modulo 8-bit quantization) — except `classic()`
/// and `void()`, which clear fields the default theme sets (a `None`
/// field where the base holds a `Some` has no spelling; the field
/// still resolves to the same value at draw time). For those the
/// test asserts the fixed point instead: one canonicalization, then
/// stable.
#[test]
fn full_export_round_trips_builtins() {
    for build in [Theme::default, Theme::dark, Theme::minimal, Theme::bw] {
        let mut expected = build();
        quantize_anchors(&mut expected);
        let yaml = hephaestus::plot::theme::export_theme(&expected);
        let loaded = load_theme(&yaml).unwrap_or_else(|e| panic!("{e}\n\n{yaml}"));
        assert_eq!(loaded, expected, "\n\nexported:\n{yaml}");
    }
    for build in [Theme::classic, Theme::void] {
        let mut theme = build();
        quantize_anchors(&mut theme);
        let export = hephaestus::plot::theme::export_theme;
        let once = load_theme(&export(&theme)).unwrap();
        let twice = load_theme(&export(&once)).unwrap();
        assert_eq!(once, twice, "\n\nexported:\n{}", export(&once));
    }
}

/// `slot: inherit` resets a slot the base sets to `Element::Inherit`
/// — the spelling a full export uses for exactly that state.
#[test]
fn inherit_spelling_resets_slot() {
    let theme = load_theme("table: { footnote: inherit }\n").unwrap();
    assert!(theme.table.footnote.is_inherit());
}

/// A diff export carries only the changed fields, and loading it
/// reproduces the modified theme.
#[test]
fn diff_export_round_trips() {
    let mut theme = Theme::bw();
    // Tweak the existing slots, the way a GUI editor would: the
    // base's fields stay, two values change.
    let mut grid = theme
        .plot
        .panel_grid_major
        .all
        .as_set()
        .cloned()
        .unwrap_or_default();
    grid.color = Some(ThemeColor::Accent);
    theme.plot.panel_grid_major.all = Element::Set(grid);
    let mut title = theme.title.as_set().cloned().unwrap_or_default();
    title.size_pt = Some(Length::Rel(1.5));
    theme.title = Element::Set(title);
    let base = Theme::bw();
    let yaml = hephaestus::plot::theme::export_theme_diff(&theme, &base, "bw");
    assert!(yaml.starts_with("extends: bw\n"), "{yaml}");
    // Two tweaks plus the title's inherited-fields — a handful of
    // lines, nowhere near a full serialization.
    assert!(yaml.lines().count() < 20, "{yaml}");
    let loaded = load_theme(&yaml).unwrap_or_else(|e| panic!("{e}\n\n{yaml}"));
    assert_eq!(loaded, theme, "\n\nexported:\n{yaml}");
}

/// The full export of `Theme::default()` reproduces the fixture's
/// content semantically: loading the export and loading the fixture
/// agree.
#[test]
fn default_export_matches_fixture() {
    let fixture = load_theme_file("tests/fixtures/theme_default.yaml").unwrap();
    let exported = load_theme(&hephaestus::plot::theme::export_theme(&Theme::default())).unwrap();
    assert_eq!(exported, fixture);
}
