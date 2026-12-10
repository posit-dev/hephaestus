//! Tests for the YAML theme loader (`theme-yaml` feature).
#![cfg(feature = "theme-yaml")]

use hephaestus::plot::theme::{
    load_theme, load_theme_file, load_theme_with_resolver, Element, HAlign, Length, Theme,
    ThemeColor, ThemeRegistry, ThemeSource,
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
    assert_eq!(theme.plot.geom.point.size_pt, Some(2.5));
    assert_eq!(theme.plot.geom.line.linewidth_pt, Some(1.5));

    // The table frame picked up its bottom side.
    let frame = theme.table.rules.body.frame.as_set().unwrap();
    assert_eq!(frame.border_widths_pt.unwrap()[2], Some(Length::Abs(1.5)));
}

/// Length arithmetic constant-folds, and bare numbers read as pt.
#[test]
fn length_arithmetic_folds() {
    let theme = load_theme("extends: default\ntext: { size: 0.5 * 11pt }").unwrap();
    assert_eq!(theme.text.size_pt, Some(Length::Abs(5.5)));

    let theme = load_theme("extends: default\ntext: { size: (4pt + 1pt) / 2 }").unwrap();
    assert_eq!(theme.text.size_pt, Some(Length::Abs(2.5)));

    let theme = load_theme("extends: default\ntitle: { size: 1.2x }").unwrap();
    let Element::Set(title) = theme.title else {
        panic!("title should be Set");
    };
    assert_eq!(title.size_pt, Some(Length::Rel(1.2)));
}

/// Margin shorthand: scalar, list, `inherit` entries and the
/// `any` map key.
#[test]
fn margin_shorthands() {
    let theme = load_theme("extends: default\npadding: [0, 0, inherit, 0]").unwrap();
    // Base padding is 5.5pt on every side; the inherit keeps bottom.
    let d = hephaestus::plot::theme::LengthAnchors::DEFAULT;
    assert_eq!(theme.padding.resolve(0.0, d), (0.0, 0.0, 5.5, 0.0));

    let theme = load_theme("extends: default\npadding: { any: 5pt, bottom: 11pt }").unwrap();
    assert_eq!(theme.padding.resolve(0.0, d), (5.0, 5.0, 11.0, 5.0));

    // A single scalar sets all four sides.
    let theme = load_theme("extends: default\npadding: 2pt").unwrap();
    assert_eq!(theme.padding.resolve(0.0, d), (2.0, 2.0, 2.0, 2.0));
}

/// A named palette definition that references its own name reads the
/// inherited definition, one level deep.
#[test]
fn palette_self_reference_reads_the_base() {
    let theme =
        load_theme("extends: default\npalette: { named: { panel: \"mix(panel, ink, 0.5)\" } }")
            .unwrap();
    // Base `panel` is mix(Paper, Ink, 0.08); the override darkens it.
    let expected = ThemeColor::mix(
        ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, 0.08),
        ThemeColor::Ink,
        0.5,
    );
    assert_eq!(theme.palette.named.get("panel"), Some(&expected));
}

/// `named: { panel: none }` removes an inherited entry where the
/// part lands; references to it fall back to ink at resolve time.
/// Spelling the removal in a *theme* document is a load error — the
/// produced theme would hold dangling references.
#[test]
fn palette_named_none_removes() {
    let part =
        hephaestus::plot::theme::load_theme_part("palette: { named: { panel: none } }").unwrap();
    let theme = Theme::default().merge(&part);
    assert!(!theme.palette.named.contains_key("panel"));
    // A removed name resolves to ink rather than erroring at draw.
    let resolved = ThemeColor::named("panel").resolve(&theme.palette);
    assert_eq!(resolved, theme.palette.ink);

    let err = load_theme("extends: default\npalette: { named: { panel: none } }").unwrap_err();
    assert!(
        err.message.contains("unknown palette color `panel`"),
        "{}",
        err.message
    );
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
    let err =
        load_theme("complete: true\npalette: { named: { brand: \"mix(brand, ink, 0.5)\" } }\n")
            .unwrap_err();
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
    // In a theme document the name is checked after the merge; a
    // theme part may legitimately reference names only its target
    // defines, so there it parses.
    let err = load_theme("extends: default\ntext: { color: brnad }").unwrap_err();
    assert!(
        err.message.contains("unknown palette color `brnad`"),
        "{}",
        err.message
    );
    let part = hephaestus::plot::theme::load_theme_part("text: { color: brnad }").unwrap();
    assert_eq!(
        part.text.unwrap().value.color,
        Some(ThemeColor::named("brnad"))
    );
}

/// A CSS keyword resolves to a fixed color.
#[test]
fn css_keyword_colors() {
    let theme = load_theme("extends: default\ntext: { color: dodgerblue }").unwrap();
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
extends: default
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
    let dir = std::env::temp_dir().join(format!("heph-theme-yaml-extends-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    let base = dir.join("base.yaml");
    let child = dir.join("child.yaml");
    let cycle_a = dir.join("cycle_a.yaml");
    let cycle_b = dir.join("cycle_b.yaml");

    std::fs::write(
        &base,
        "complete: true\ntext: { size: 13pt }\npalette: { accent: \"#ff0000\" }\n",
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
extends: default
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
    let theme = load_theme(
        "extends: default\nrich_text: { base: empty, selectors: { em: { italic: true } } }",
    )
    .unwrap();
    assert_eq!(theme.rich_text.len(), 1);
    assert_eq!(theme.rich_text.get("em").unwrap().italic, Some(true));
}

/// Rich lengths take all four units, and a partial margin shorthand
/// inherits its unset sides from the base entry.
#[test]
fn rich_text_lengths_and_partial_margins() {
    let theme = load_theme(
        r##"
extends: default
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
/// theme (anchors modulo 8-bit quantization) — including `classic()`
/// and `void()`, whose cleared fields spell `null` / `none`.
#[test]
fn full_export_round_trips_builtins() {
    for build in [
        Theme::default,
        Theme::dark,
        Theme::minimal,
        Theme::bw,
        Theme::classic,
        Theme::void,
    ] {
        let mut expected = build();
        quantize_anchors(&mut expected);
        let yaml = hephaestus::plot::theme::export_theme(&expected);
        let loaded = load_theme(&yaml).unwrap_or_else(|e| panic!("{e}\n\n{yaml}"));
        assert_eq!(loaded, expected, "\n\nexported:\n{yaml}");
    }
}

/// A theme exercising the format's full surface — per-side border
/// arrays, a mixed font chain, margins, anchored lengths, per-channel
/// and per-side slots, legend variants, a rich-text sheet, table
/// rules — round-trips through a full export and through a diff
/// export against `default`.
#[test]
fn kitchen_sink_round_trips() {
    let source = r##"
extends: default

palette:
  named:
    brand: "#336699"
    soft: mix(paper, ink, 0.25)
    faint: alpha(brand, 0.5)

text:
  font:
    family: [Inter, sans-serif]
    weight: 450
    features: { kern: 1, tnum: 0 }
  size: 10.5pt

title: { size: 0.5 * text.size, margin: [0, 0, inherit, 0] }

plot:
  panel:
    border:
      color: tick
      width: 1pt
      sides:
        width: [1pt, 2pt]
        color: [ink, tick, accent, brand]
        linetype: [dashed, solid, dashdot, [4, 2]]
        style: [single, double]
  axis:
    x:
      bottom: { title: { size: 1.1x }, tick_length: 4pt }
    y:
      line: blank
  legend_variants:
    compact:
      padding: 2pt
      key: { width: 8pt, height: 8pt }
  geom:
    point: { size: 3pt, fill: brand }
    text: { size: 9pt, anchor_x: 0.5 }

table:
  rules:
    body:
      horizontal:
        color: soft
        width: 0.5pt
        linetype: dotted

rich_text:
  base: default
  selectors:
    strong: { color: brand, weight: 800 }
    list: { bullet: ["a, b", "-"] }
"##;
    let mut theme = load_theme(source).unwrap();
    quantize_anchors(&mut theme);

    let full = hephaestus::plot::theme::export_theme(&theme);
    let loaded = load_theme(&full).unwrap_or_else(|e| panic!("{e}\n\n{full}"));
    assert_eq!(loaded, theme, "\n\nfull export:\n{full}");

    let diff = hephaestus::plot::theme::export_theme_diff(&theme, &Theme::default(), "default");
    let loaded = load_theme(&diff).unwrap_or_else(|e| panic!("{e}\n\n{diff}"));
    assert_eq!(loaded, theme, "\n\ndiff export:\n{diff}");
}

/// `slot: inherit` resets a slot the base sets to `Element::Inherit`
/// — the spelling a full export uses for exactly that state.
#[test]
fn inherit_spelling_resets_slot() {
    let theme = load_theme("extends: default\ntable: { footnote: inherit }\n").unwrap();
    assert!(theme.table.footnote.is_inherit());
}

// ─── Field resets (null / none) ────────────────────────────────────

/// `field: null` clears a field the base sets — on the root elements,
/// inside a slot, and on a font sub-field.
#[test]
fn null_resets_a_field_the_base_sets() {
    let default = Theme::default();
    // The root text is fully populated — every reset below starts
    // from a `Some`.
    assert!(default.text.size_pt.is_some() && default.text.color.is_some());
    let theme = load_theme("extends: default\ntext: { size: null }\n").unwrap();
    assert_eq!(theme.text.size_pt, None);
    let theme = load_theme("extends: default\ntext: { color: null }\n").unwrap();
    assert_eq!(theme.text.color, None);

    // Inside an element slot the same applies, post-cascade.
    let default_title = default.title.as_set().unwrap();
    assert!(default_title.size_pt.is_some() && default_title.font.weight.is_some());
    let theme = load_theme("extends: default\ntitle: { size: null }\n").unwrap();
    assert_eq!(theme.title.as_set().unwrap().size_pt, None);
    let theme = load_theme("extends: default\ntitle: { font: { weight: null } }\n").unwrap();
    assert_eq!(theme.title.as_set().unwrap().font.weight, None);
}

/// `none` is the color spelling of the reset; `null` is accepted too.
#[test]
fn none_resets_a_color_the_base_sets() {
    let default = Theme::default();
    let axis_text = default.plot.axis.all.text.as_set().unwrap();
    assert!(axis_text.color.is_some());
    for spelling in ["none", "null"] {
        let theme = load_theme(&format!(
            "extends: default\nplot: {{ axis: {{ all: {{ text: {{ color: {spelling} }} }} }} }}\n"
        ))
        .unwrap();
        assert_eq!(
            theme.plot.axis.all.text.as_set().unwrap().color,
            None,
            "{spelling}"
        );
    }
    // And on the terminal no-color field, an outline a parent set.
    let theme =
        load_theme("extends: default\ntext: { text_stroke: red }\ntitle: { text_stroke: none }\n")
            .unwrap();
    assert_eq!(theme.title.as_set().unwrap().text_stroke, None);
    assert!(theme.text.text_stroke.is_some());
}

/// The typed axis fields take `null` too.
#[test]
fn null_resets_axis_typed_fields() {
    let default = Theme::default();
    assert!(default.plot.axis.all.tick_length.is_some());
    let theme =
        load_theme("extends: default\nplot: { axis: { all: { tick_length: null } } }\n").unwrap();
    assert_eq!(theme.plot.axis.all.tick_length, None);
}

/// A table cell's sparse padding resets with `null`.
#[test]
fn null_resets_table_cell_padding() {
    let default = Theme::default();
    assert!(default.table.heading.all.padding.is_some());
    let theme =
        load_theme("extends: default\ntable: { heading: { all: { padding: null } } }\n").unwrap();
    assert_eq!(theme.table.heading.all.padding, None);
}

/// A geom color accepts `null` alongside `none` — both pin the
/// channel-or-nothing state.
#[test]
fn null_resets_geom_color() {
    assert!(Theme::default().plot.geom.point.fill.is_some());
    for spelling in ["none", "null"] {
        let theme = load_theme(&format!(
            "extends: default\nplot: {{ geom: {{ point: {{ fill: {spelling} }} }} }}\n"
        ))
        .unwrap();
        assert_eq!(theme.plot.geom.point.fill, None, "{spelling}");
    }
}

/// A diff export spells a cleared field `null` and loads back to the
/// modified theme.
#[test]
fn diff_export_spells_cleared_fields() {
    let mut theme = Theme::bw();
    let mut title = theme.title.as_set().cloned().unwrap_or_default();
    title.size_pt = None;
    theme.title = Element::Set(title);
    let mut grid = theme
        .plot
        .panel_grid_major
        .all
        .as_set()
        .cloned()
        .unwrap_or_default();
    grid.color = None;
    theme.plot.panel_grid_major.all = Element::Set(grid);
    let yaml = hephaestus::plot::theme::export_theme_diff(&theme, &Theme::bw(), "bw");
    assert!(yaml.contains("size: null"), "{yaml}");
    assert!(yaml.contains("color: none"), "{yaml}");
    let loaded = load_theme(&yaml).unwrap_or_else(|e| panic!("{e}\n\n{yaml}"));
    assert_eq!(loaded, theme, "\n\nexported:\n{yaml}");
}

// ─── Angles and border shorthands ──────────────────────────────────

/// `angle` takes a `deg`, `rad` or `pi` suffix alongside a bare
/// number of degrees; the font style's `oblique` shares the grammar.
#[test]
fn angle_accepts_unit_suffixes() {
    use hephaestus::plot::theme::{FontStyle, Rotation};
    for (spelling, deg) in [
        ("45", 45.0),
        ("45deg", 45.0),
        ("0.5rad", 28.647_89),
        ("1.5pi", 270.0),
    ] {
        let theme = load_theme(&format!(
            "extends: default\ntitle: {{ angle: {spelling} }}\n"
        ))
        .unwrap();
        let Rotation::Degrees(d) = theme.title.as_set().unwrap().angle.unwrap() else {
            panic!("{spelling} did not parse as degrees");
        };
        assert!((d - deg).abs() < 1e-4, "{spelling}: {d} vs {deg}");
    }
    let theme =
        load_theme("extends: default\ntitle: { font: { style: { oblique: 0.25pi } } }\n").unwrap();
    let FontStyle::Oblique(d) = theme.title.as_set().unwrap().font.style.unwrap() else {
        panic!("oblique did not parse");
    };
    assert!((d - 45.0).abs() < 1e-4);
}

/// A 1–4 entry list on a rect element's `color` / `width` / `style`
/// expands into the per-side border arrays, exactly like under
/// `sides:`.
#[test]
fn rect_border_fields_take_side_shorthand_lists() {
    use hephaestus::plot::theme::LineStyle;
    let theme = load_theme(
        "extends: default\nplot: { panel: { border: { color: [blue, red], width: [0, 1pt], style: [double, single] } } }\n",
    )
    .unwrap();
    let border = theme.plot.panel_border.as_set().unwrap();
    let colors = border.border_colors.as_ref().unwrap();
    assert_eq!(colors[0], colors[2]);
    assert_eq!(colors[1], colors[3]);
    assert_ne!(colors[0], colors[1]);
    assert_eq!(
        border.border_widths_pt.unwrap(),
        [
            Some(Length::Abs(0.0)),
            Some(Length::Abs(1.0)),
            Some(Length::Abs(0.0)),
            Some(Length::Abs(1.0))
        ]
    );
    let styles = border.border_styles.unwrap();
    assert_eq!(styles[0], Some(LineStyle::Double));
    assert_eq!(styles[1], Some(LineStyle::Single));
}

/// `blank` on a border side suppresses that side only; the other
/// sides keep falling back to the scalar fields.
#[test]
fn blank_on_a_border_side() {
    let theme = load_theme(
        "extends: default\nplot: { panel: { border: { color: ink, width: 1pt, sides: { bottom: blank } } } }\n",
    )
    .unwrap();
    let border = theme.plot.panel_border.as_set().unwrap();
    let widths = border.border_widths_pt.unwrap();
    assert_eq!(widths[2], Some(Length::Abs(0.0)));
    assert_eq!(widths[0], None);
}

// ─── Root anchors ──────────────────────────────────────────────────

/// Root-anchor atoms parse symbolically: bare, scaled, and divided
/// forms, as `Length::Anchored` — not folded against any value.
#[test]
fn root_anchor_atoms_parse() {
    use hephaestus::plot::theme::LengthAnchor;
    let theme = load_theme(
        "extends: default\ntitle: { margin: [0, 0, 0.5 * text.size, 0] }\nplot: { axis: { all: { tick_length: 2 * line.width, tick_gap: text.lineheight / 4 } } }\n",
    )
    .unwrap();
    let margin = theme.title.as_set().unwrap().margin.unwrap();
    assert_eq!(
        margin.bottom,
        Some(Length::Anchored(LengthAnchor::TextSize, 0.5))
    );
    let axis = &theme.plot.axis.all;
    assert_eq!(
        axis.tick_length,
        Some(Length::Anchored(LengthAnchor::LineWidth, 2.0))
    );
    assert_eq!(
        axis.tick_gap,
        Some(Length::Anchored(LengthAnchor::TextLineheight, 0.25))
    );
}

/// Anchor atoms cannot be added to plain lengths, multiplied
/// together, divided into, or combined with the parent-relative
/// unit; an unknown anchor name is an error.
#[test]
fn root_anchor_misuse_errors() {
    for bad in [
        "text.size + 2pt",
        "text.size * line.width",
        "2pt / text.size",
        "text.size * 2x",
        "text.color",
    ] {
        let err = load_theme(&format!("title: {{ margin: [0, 0, {bad}, 0] }}\n")).unwrap_err();
        assert!(err.to_string().contains("title"), "{bad}: {err}");
    }
}

/// Anchored lengths resolve against the *effective* root at draw
/// time: an `extends` child that overrides the root text size
/// re-anchors the base's referenced lengths, the live-propagation a
/// baked reference could not give.
#[test]
fn root_anchors_follow_the_effective_root() {
    let theme = load_theme(
        "extends: bw\ntext: { size: 20pt }\ntitle: { margin: [0, 0, 0.5 * text.size, 0] }\n",
    )
    .unwrap();
    let anchors = hephaestus::plot::theme::LengthAnchors::from_theme(&theme);
    assert_eq!(anchors.text_size_pt, 20.0);
    let margin = theme.title.as_set().unwrap().margin.unwrap();
    assert_eq!(margin.bottom.unwrap().resolve(0.0, anchors), 10.0);

    // A `bw` margin spelled against its own root re-reads the
    // child's 20pt root when the child changes it.
    let mut base = Theme::bw();
    let mut title = base.title.as_set().cloned().unwrap_or_default();
    title.margin.as_mut().unwrap().bottom = Some(Length::Anchored(
        hephaestus::plot::theme::LengthAnchor::TextSize,
        1.0,
    ));
    base.title = Element::Set(title);
    let yaml = hephaestus::plot::theme::export_theme_diff(&base, &Theme::bw(), "bw");
    let theme = load_theme(&format!("{yaml}\ntext: {{ size: 20pt }}\n")).unwrap();
    let anchors = hephaestus::plot::theme::LengthAnchors::from_theme(&theme);
    let margin = theme.title.as_set().unwrap().margin.unwrap();
    assert_eq!(margin.bottom.unwrap().resolve(0.0, anchors), 20.0);
}

/// An anchor referenced inside its own root element resolves against
/// the concrete defaults, so an anchor never depends on itself.
#[test]
fn root_anchor_in_own_element_reads_the_default() {
    let theme = load_theme("extends: default\ntext: { size: 2 * text.size }\n").unwrap();
    let anchors = hephaestus::plot::theme::LengthAnchors::from_theme(&theme);
    assert_eq!(anchors.text_size_pt, 22.0);
}

/// The exporter spells anchored lengths with the anchor name, and
/// the spelling loads back to the same theme.
#[test]
fn root_anchor_export_round_trips() {
    let mut theme = Theme::default();
    let mut title = theme.title.as_set().cloned().unwrap_or_default();
    title.margin.as_mut().unwrap().bottom = Some(Length::Anchored(
        hephaestus::plot::theme::LengthAnchor::TextSize,
        0.5,
    ));
    theme.title = Element::Set(title);
    let yaml = hephaestus::plot::theme::export_theme(&theme);
    assert!(yaml.contains("0.5 * text.size"), "{yaml}");
    let loaded = load_theme(&yaml).unwrap_or_else(|e| panic!("{e}\n\n{yaml}"));
    // The accent anchor round-trips through 8-bit hex (see
    // `default_theme_fixture_round_trips`).
    theme.palette.accent = hephaestus::color::Color::from_rgba8(0x33, 0x73, 0xd9, 255);
    assert_eq!(loaded, theme, "\n\nexported:\n{yaml}");
}

/// Per-side border dash patterns export to a spelling the loader
/// reads back — a shared word when all sides agree, a `linetype`
/// per-side shorthand sequence when they differ — including the
/// all-`solid` array and unnamed custom patterns.
#[test]
fn border_linetype_export_round_trips() {
    use hephaestus::plot::theme::RectElement;
    use hephaestus::style_vocab::LinetypeStep;
    use std::sync::Arc;

    let custom: Arc<[LinetypeStep]> =
        Arc::from(vec![LinetypeStep::Dash(4.0), LinetypeStep::Gap(2.0)]);
    for linetypes in [
        // Differing patterns, one of them `solid`, one unnamed.
        [
            Some(hephaestus::linetype::dashed()),
            Some(Arc::from([])),
            Some(hephaestus::linetype::dashdot()),
            Some(custom.clone()),
        ],
        // All four sides `solid`.
        [
            Some(Arc::from([])),
            Some(Arc::from([])),
            Some(Arc::from([])),
            Some(Arc::from([])),
        ],
        // All four sides sharing one unnamed pattern.
        [
            Some(custom.clone()),
            Some(custom.clone()),
            Some(custom.clone()),
            Some(custom.clone()),
        ],
    ] {
        let mut theme = Theme::default();
        let border = RectElement {
            color: Some(ThemeColor::Ink),
            linewidth_pt: Some(Length::Abs(1.0)),
            border_linetypes: Some(linetypes),
            ..RectElement::default()
        };
        theme.plot.panel_border = Element::Set(border);
        let yaml = hephaestus::plot::theme::export_theme(&theme);
        let loaded = load_theme(&yaml).unwrap_or_else(|e| panic!("{e}\n\n{yaml}"));
        // The accent anchor round-trips through 8-bit hex (see
        // `default_theme_fixture_round_trips`).
        theme.palette.accent = hephaestus::color::Color::from_rgba8(0x33, 0x73, 0xd9, 255);
        assert_eq!(loaded, theme, "\n\nexported:\n{yaml}");
    }
}

/// A fallback chain mixing named and generic families loads, exports,
/// and re-loads unchanged.
#[test]
fn mixed_font_chain_round_trips() {
    let mut theme =
        load_theme("extends: default\ntext: { font: { family: [Inter, sans-serif] } }").unwrap();
    let yaml = hephaestus::plot::theme::export_theme(&theme);
    let loaded = load_theme(&yaml).unwrap_or_else(|e| panic!("{e}\n\n{yaml}"));
    // The accent anchor round-trips through 8-bit hex (see
    // `default_theme_fixture_round_trips`).
    theme.palette.accent = hephaestus::color::Color::from_rgba8(0x33, 0x73, 0xd9, 255);
    assert_eq!(loaded, theme, "\n\nexported:\n{yaml}");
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
    assert!(
        yaml.starts_with("api_version: hep/v1\nextends: bw\n"),
        "{yaml}"
    );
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

// ─── Host registry (@name) and document metadata ───────────────────

/// `extends: "@name"` resolves through the host's resolver, and the
/// resolved theme may itself extend a built-in or another `@name`.
#[test]
fn at_name_resolves_through_registry() {
    let registry = |name: &str| match name {
        "corp" => Some(ThemeSource::from(
            r##"
extends: minimal
palette: { accent: "#ff0000" }
text: { size: 20pt }
"##,
        )),
        "dept" => Some(ThemeSource::from(
            r#"extends: "@corp"
title: { align: center }
"#,
        )),
        _ => None,
    };
    let theme = load_theme_with_resolver(r##"extends: "@corp""##, registry).unwrap();
    assert_eq!(
        theme.palette.accent,
        hephaestus::color::Color::from_rgba8(0xff, 0, 0, 255)
    );
    assert_eq!(theme.text.size_pt, Some(Length::Abs(20.0)));
    // A registry theme with no fill override is the minimal base's.
    assert!(theme.plot.panel_background.is_blank());
    // Names nest: the document extends a theme that extends another.
    let theme = load_theme_with_resolver(r#"extends: "@dept""#, registry).unwrap();
    assert_eq!(theme.text.size_pt, Some(Length::Abs(20.0)));
    assert_eq!(theme.title.as_set().unwrap().align, Some(HAlign::Center));
}

/// A `@name` the registry doesn't hold — and any `@name` at all
/// without a resolver — is a load error, not a path lookup.
#[test]
fn unknown_at_name_errors() {
    let err = load_theme(r#"extends: "@corp""#).unwrap_err();
    assert!(
        err.to_string().contains("no resolver"),
        "unexpected error: {err}"
    );
    let err = load_theme_with_resolver(r#"extends: "@corp""#, |_| None).unwrap_err();
    assert!(
        err.to_string().contains("unknown theme `@corp`"),
        "unexpected error: {err}"
    );
}

/// A cycle through registry names is a load error naming the chain.
#[test]
fn at_name_cycle_errors() {
    let registry = |name: &str| match name {
        "a" => Some(ThemeSource::from(r#"extends: "@b""#)),
        "b" => Some(ThemeSource::from(r#"extends: "@a""#)),
        _ => None,
    };
    let err = load_theme_with_resolver(r#"extends: "@a""#, registry).unwrap_err();
    assert!(
        err.to_string().contains("extends cycle: @a → @b → @a"),
        "unexpected error: {err}"
    );
}

/// `name` / `description` / `version` parse as inert metadata:
/// accepted by every entry point, returned by the `_with_meta`
/// variants, never consulted during loading.
#[test]
fn document_metadata_parses() {
    let source = r#"
name: Corporate dark
description: Brand theme for slide decks
version: 1.2
extends: default
text: { size: 13pt }
"#;
    let (theme, meta) = hephaestus::plot::theme::load_theme_with_meta(source).unwrap();
    assert_eq!(theme.text.size_pt, Some(Length::Abs(13.0)));
    assert_eq!(meta.name.as_deref(), Some("Corporate dark"));
    assert_eq!(
        meta.description.as_deref(),
        Some("Brand theme for slide decks")
    );
    assert_eq!(meta.version.as_deref(), Some("1.2"));
    // The plain entry points accept the keys and discard them.
    let theme = load_theme(source).unwrap();
    assert_eq!(theme.text.size_pt, Some(Length::Abs(13.0)));
}

// ─── Folder registry ───────────────────────────────────────────────

/// Write `(file_stem, contents)` pairs as `.yaml` files into a fresh
/// temp directory and return its path.
fn registry_dir(tag: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
    let dir =
        std::env::temp_dir().join(format!("heph-theme-registry-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (stem, contents) in files {
        std::fs::write(dir.join(format!("{stem}.yaml")), contents).unwrap();
    }
    dir
}

/// The registry indexes by the `name:` key — not the filename — and
/// `entries()` is the picker listing; `load()` applies the theme.
#[test]
fn registry_indexes_by_embedded_name() {
    let dir = registry_dir(
        "basic",
        &[
            (
                "whatever-file-name",
                "name: Corporate\ndescription: Brand look\nversion: 2\ncomplete: true\ntext: { size: 17pt }\n",
            ),
            ("unnamed", "text: { size: 30pt }\n"),
        ],
    );
    let registry = ThemeRegistry::load_dir(&dir).unwrap();
    let listed: Vec<_> = registry.entries().collect();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].0, "Corporate");
    assert!(listed[0].2.ends_with("whatever-file-name.yaml"));
    assert_eq!(listed[0].1.description.as_deref(), Some("Brand look"));
    assert_eq!(listed[0].1.version.as_deref(), Some("2"));

    let theme = registry.load_theme("Corporate").unwrap();
    assert_eq!(theme.text.size_pt, Some(Length::Abs(17.0)));
    let err = registry.load("unnamed").unwrap_err();
    assert!(err.to_string().contains("unknown theme"), "{err}");

    std::fs::remove_dir_all(&dir).ok();
}

/// Duplicate names, built-in collisions and `@`-prefixed names are
/// registration errors naming the offending files.
#[test]
fn registry_rejects_unreachable_names() {
    let dir = registry_dir("dup", &[("a", "name: Same\n"), ("b", "name: Same\n")]);
    let err = ThemeRegistry::load_dir(&dir).unwrap_err();
    assert!(
        err.to_string().contains("duplicate theme name `Same`"),
        "{err}"
    );
    std::fs::remove_dir_all(&dir).ok();

    let dir = registry_dir("builtin", &[("x", "name: bw\n")]);
    let err = ThemeRegistry::load_dir(&dir).unwrap_err();
    assert!(err.to_string().contains("built-in"), "{err}");
    std::fs::remove_dir_all(&dir).ok();

    let dir = registry_dir("atsign", &[("x", "name: \"@foo\"\n")]);
    let err = ThemeRegistry::load_dir(&dir).unwrap_err();
    assert!(err.to_string().contains("starts with `@`"), "{err}");
    std::fs::remove_dir_all(&dir).ok();
}

/// A registry theme's path-relative `extends` resolves against the
/// registry folder, and its `@name` extends against the registry —
/// from both `load()` and a document loaded with `resolver()`.
#[test]
fn registry_base_dirs_and_chains() {
    let dir = registry_dir(
        "chains",
        &[
            ("base", "complete: true\ntext: { size: 13pt }\n"),
            (
                "mid",
                "name: mid\nextends: base.yaml\ntitle: { align: end }\n",
            ),
            (
                "top",
                "name: top\nextends: \"@mid\"\ncaption: { align: end }\n",
            ),
        ],
    );
    let registry = ThemeRegistry::load_dir(&dir).unwrap();

    let theme = registry.load_theme("top").unwrap();
    assert_eq!(theme.text.size_pt, Some(Length::Abs(13.0)));
    assert_eq!(theme.title.as_set().unwrap().align, Some(HAlign::End));
    assert_eq!(theme.caption.as_set().unwrap().align, Some(HAlign::End));

    // A document from elsewhere referencing the registry by name.
    let theme = load_theme_with_resolver(r#"extends: "@top""#, registry.resolver()).unwrap();
    assert_eq!(theme.text.size_pt, Some(Length::Abs(13.0)));

    // Self-extension through the registry is a cycle, not recursion.
    let dir2 = registry_dir("selfref", &[("x", "name: loopy\nextends: \"@loopy\"\n")]);
    let registry = ThemeRegistry::load_dir(&dir2).unwrap();
    let err = registry.load("loopy").unwrap_err();
    assert!(err.to_string().contains("cycle"), "{err}");

    std::fs::remove_dir_all(&dir).ok();
    std::fs::remove_dir_all(&dir2).ok();
}

// ─── Format header ─────────────────────────────────────────────────

/// `api_version: hep/v1` is accepted; anything else is a load error
/// naming the supported version. Exports always carry the header.
#[test]
fn api_version_validated() {
    let theme =
        load_theme("api_version: hep/v1\nextends: default\ntext: { size: 14pt }\n").unwrap();
    assert_eq!(theme.text.size_pt, Some(Length::Abs(14.0)));

    let err = load_theme("api_version: hep/v2\n").unwrap_err();
    assert!(
        err.to_string()
            .contains("unsupported api_version `hep/v2` — this build reads `hep/v1`"),
        "{err}"
    );
    let err = load_theme("api_version: 3\n").unwrap_err();
    assert!(err.to_string().contains("unsupported api_version"), "{err}");

    let yaml = hephaestus::plot::theme::export_theme(&Theme::default());
    assert!(yaml.starts_with("api_version: hep/v1\n"), "{yaml}");
    let loaded = load_theme(&yaml).unwrap();
    let mut expected = Theme::default();
    quantize_anchors(&mut expected);
    assert_eq!(loaded, expected);
}

// ─── complete: true ────────────────────────────────────────────────

/// A `complete` document merges over the null theme rather than
/// `Theme::default()`: slots it never mentions are `Inherit`, its
/// geom / legend numerics are unset (the draw-time format constants
/// read through), the palette carries no named colors, and margins
/// are zeroed.
#[test]
fn complete_merges_over_null_theme() {
    let loaded = load_theme("complete: true\ntext: { size: 12pt }\n").unwrap();
    let mut expected = Theme::null();
    expected.text.size_pt = Some(Length::Abs(12.0));
    assert_eq!(loaded, expected);

    // The null spots, spot-checked: nothing from `Theme::default()`
    // leaks through.
    assert!(matches!(loaded.title, Element::Inherit));
    assert!(loaded.palette.named.is_empty());
    assert_eq!(loaded.plot.geom.point.fill, None);
    assert_eq!(loaded.plot.geom.point.size_pt, None);
    assert_eq!(loaded.plot.legend.key.width, None);
    assert_eq!(
        loaded.plot.legend.padding,
        hephaestus::plot::theme::Margin::ZERO
    );
}

/// `complete` may extend a *theme* — the part merges over it — but
/// extending a theme part leaves it no base, which is a load error.
#[test]
fn complete_extends_a_theme_but_not_a_part() {
    let theme = load_theme("complete: true\nextends: dark\ntext: { size: 9pt }\n").unwrap();
    assert_eq!(theme.text.size_pt, Some(Length::Abs(9.0)));
    // The extended theme fills everything the file doesn't state.
    assert_eq!(theme.margin, Theme::dark().margin);

    let dir = std::env::temp_dir().join(format!("heph-theme-yaml-complete-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let part_file = dir.join("part.yaml");
    std::fs::write(&part_file, "text: { size: 8pt }\n").unwrap();
    let err = load_theme(&format!(
        "complete: true\nextends: {}\n",
        part_file.display()
    ))
    .unwrap_err();
    assert!(err.to_string().contains("needs a theme base"), "{err}");
    std::fs::remove_dir_all(&dir).ok();
}

/// The full export of the default theme spells every field
/// explicitly, so it round-trips over the null base too: sealing it
/// with `complete: true` reproduces the theme exactly.
#[test]
fn complete_exported_default_round_trips() {
    let yaml = hephaestus::plot::theme::export_theme(&Theme::default());
    assert!(yaml.contains("complete: true"), "{yaml}");
    let loaded = load_theme(&yaml).unwrap();
    let mut expected = Theme::default();
    quantize_anchors(&mut expected);
    assert_eq!(loaded, expected);
}

/// `complete: false` is the explicit spelling of a theme *part*:
/// the document loads as a sparse override, and `load_theme`
/// refuses it.
#[test]
fn complete_false_loads_as_a_part() {
    let part = hephaestus::plot::theme::load_theme_part("complete: false\ntext: { size: 12pt }\n")
        .unwrap();
    assert_eq!(part.text.unwrap().value.size_pt, Some(Length::Abs(12.0)));
    let err = load_theme("complete: false\ntext: { size: 12pt }\n").unwrap_err();
    assert!(err.to_string().contains("theme part"), "{err}");
}

// ─── Theme parts ───────────────────────────────────────────────────

/// A bare document loads as a sparse part: what the file states is
/// set, everything else has no opinion.
#[test]
fn part_loads_sparse() {
    let part = hephaestus::plot::theme::load_theme_part("text: { size: 14pt }\n").unwrap();
    let text = part.text.as_ref().unwrap();
    assert_eq!(text.value.size_pt, Some(Length::Abs(14.0)));
    assert!(text.value.color.is_none());
    assert!(part.title.is_none() && part.plot.is_none() && part.palette.is_none());

    // Applied over a theme, only the stated field changes.
    let merged = Theme::default().merge(&part);
    assert_eq!(merged.text.size_pt, Some(Length::Abs(14.0)));
    assert_eq!(merged.text.color, Theme::default().text.color);
}

/// The motivating case: a part that removes vertical grid lines
/// leaves the horizontal ones (and the shared `all` slot) alone.
#[test]
fn part_blanks_one_grid_channel_only() {
    let part = hephaestus::plot::theme::load_theme_part(
        "plot: { panel: { grid: { major: { y: blank } } } }\n",
    )
    .unwrap();
    let merged = Theme::default().merge(&part);
    let grid = &merged.plot.panel_grid_major;
    assert!(grid.by_channel[1].is_blank(), "y grid blanked");
    assert!(grid.by_channel[0].is_inherit(), "x grid keeps its slot");
    assert!(grid.all.as_set().is_some(), "the shared hairline stays");
}

/// A geom tweak merges field-by-field: sibling defaults survive.
#[test]
fn part_geom_tweak_keeps_sibling_defaults() {
    let part =
        hephaestus::plot::theme::load_theme_part("plot: { geom: { point: { size: 8pt } } }\n")
            .unwrap();
    let merged = Theme::default().merge(&part);
    assert_eq!(merged.plot.geom.point.size_pt, Some(8.0));
    assert_eq!(
        merged.plot.geom.point.fill,
        Theme::default().plot.geom.point.fill
    );
    assert_eq!(merged.plot.geom.line, Theme::default().plot.geom.line);
}

/// A part's self-referencing named color substitutes against the
/// palette where it lands — different targets, different results.
#[test]
fn part_palette_self_reference_is_target_relative() {
    let part = hephaestus::plot::theme::load_theme_part(
        "palette: { named: { panel: \"mix(panel, ink, 0.5)\" } }\n",
    )
    .unwrap();
    for base in [Theme::default(), Theme::bw()] {
        let expected = ThemeColor::mix(base.palette.named["panel"].clone(), ThemeColor::Ink, 0.5);
        let merged = base.merge(&part);
        assert_eq!(merged.palette.named.get("panel"), Some(&expected));
    }
}

/// A part extending another part composes: the child layers over the
/// parent, and `complete: true` against a part base is a load error.
#[test]
fn part_extends_part_composes() {
    let dir = std::env::temp_dir().join(format!("heph-theme-yaml-parts-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("base.yaml"), "text: { size: 13pt, color: ink }\n").unwrap();
    std::fs::write(
        dir.join("child.yaml"),
        "extends: base.yaml\ntext: { size: 15pt }\ntitle: { align: end }\n",
    )
    .unwrap();

    let part = hephaestus::plot::theme::load_theme_part_file(dir.join("child.yaml")).unwrap();
    let text = part.text.as_ref().unwrap();
    assert_eq!(text.value.size_pt, Some(Length::Abs(15.0)), "child wins");
    assert_eq!(text.value.color, Some(ThemeColor::Ink), "parent survives");
    assert!(part.title.is_some());

    let err = hephaestus::plot::theme::load_theme_file(dir.join("child.yaml")).unwrap_err();
    assert!(err.to_string().contains("theme part"), "{err}");

    std::fs::remove_dir_all(&dir).ok();
}

/// `complete: false` naming a theme is a contradiction; kind
/// mismatches point at the right loader in both directions.
#[test]
fn kind_mismatch_errors_guide_to_the_right_loader() {
    let err = load_theme("complete: false\nextends: dark\n").unwrap_err();
    assert!(
        err.to_string().contains("complete by construction"),
        "{err}"
    );

    let err = load_theme("text: { size: 9pt }\n").unwrap_err();
    assert!(err.to_string().contains("load_theme_part"), "{err}");

    let err = hephaestus::plot::theme::load_theme_part("complete: true\ntext: { size: 9pt }\n")
        .unwrap_err();
    assert!(err.to_string().contains("load_theme"), "{err}");
}

/// A document extending a theme with no `complete` key is a theme —
/// the kind follows the extends target.
#[test]
fn extends_a_theme_infers_theme_kind() {
    let theme = load_theme("extends: dark\ntext: { size: 9pt }\n").unwrap();
    assert_eq!(theme.text.size_pt, Some(Length::Abs(9.0)));
    assert_eq!(theme.margin, Theme::dark().margin);
}

/// The registry loads each document as its own kind, and the typed
/// loaders refuse the wrong one.
#[test]
fn registry_loads_parts_and_themes_by_kind() {
    let dir = registry_dir(
        "kinds",
        &[
            ("part", "name: tweak\ntext: { size: 16pt }\n"),
            (
                "theme",
                "name: full\ncomplete: true\ntext: { size: 10pt }\n",
            ),
        ],
    );
    let registry = ThemeRegistry::load_dir(&dir).unwrap();

    use hephaestus::plot::theme::LoadedTheme;
    assert!(matches!(
        registry.load("tweak").unwrap(),
        LoadedTheme::Part(_)
    ));
    assert!(matches!(
        registry.load("full").unwrap(),
        LoadedTheme::Theme(_)
    ));

    let part = registry.load_part("tweak").unwrap();
    assert_eq!(part.text.unwrap().value.size_pt, Some(Length::Abs(16.0)));
    let theme = registry.load_theme("full").unwrap();
    assert_eq!(theme.text.size_pt, Some(Length::Abs(10.0)));

    let err = registry.load_theme("tweak").unwrap_err();
    assert!(err.to_string().contains("theme part"), "{err}");

    std::fs::remove_dir_all(&dir).ok();
}

/// An exported part re-loads to an equivalent part: what it states —
/// including a palette removal — survives the round trip.
#[test]
fn exported_part_round_trips() {
    let part = hephaestus::plot::theme::load_theme_part(
        r##"
palette: { named: { brand: "#336699", panel: none } }
margin: [0, 2pt, 0, 0]
text: { size: 14pt }
plot:
  panel: { grid: { major: { y: blank } } }
  geom: { point: { size: 8pt } }
"##,
    )
    .unwrap();
    let yaml = hephaestus::plot::theme::export_theme_part(&part);
    let reloaded =
        hephaestus::plot::theme::load_theme_part(&yaml).unwrap_or_else(|e| panic!("{e}\n\n{yaml}"));
    // Equivalent where it lands, not necessarily field-for-field:
    // compare the merged themes.
    assert_eq!(
        Theme::default().merge(&reloaded),
        Theme::default().merge(&part),
        "\n\nexported:\n{yaml}"
    );
}

/// Strings holding flow-indicator characters quote on export, so an
/// inline list reloads as the same entries — a bullet `"a, b"` stays
/// one string, not two.
#[test]
fn flow_indicator_strings_round_trip() {
    let part = hephaestus::plot::theme::load_theme_part(
        r##"rich_text: { selectors: { list: { bullet: ["a, b", "-"] } } }
text: { font: { family: ["Family, With Comma"] } }
"##,
    )
    .unwrap();
    let yaml = hephaestus::plot::theme::export_theme_part(&part);
    let reloaded =
        hephaestus::plot::theme::load_theme_part(&yaml).unwrap_or_else(|e| panic!("{e}\n\n{yaml}"));
    assert_eq!(
        Theme::default().merge(&reloaded),
        Theme::default().merge(&part),
        "\n\nexported:\n{yaml}"
    );
}

/// A palette name the color grammar cannot tokenize is a load error,
/// not a definition no reference can reach.
#[test]
fn untokenizable_palette_name_rejected() {
    let err = load_theme("palette: { named: { brand-red: \"#336699\" } }").unwrap_err();
    assert!(err.to_string().contains("letters, digits"), "{err}");
}

/// Non-finite numbers and out-of-range fractions are load errors
/// wherever they appear — never values that export un-loadably.
#[test]
fn non_finite_and_out_of_range_rejected() {
    for source in [
        "text: { size: .nan }",
        "text: { size: .inf }",
        "text: { size: \"1e308 * 10\" }",
        "text: { angle: NaNdeg }",
        "title: { color: \"mix(paper, ink, 5)\" }",
        "title: { color: \"alpha(ink, 1.5)\" }",
        "plot: { geom: { image: { opacity: 2 } } }",
        "text: { font: { features: { liga: 1.5 } } }",
        "text: { font: { features: { liga: -1 } } }",
    ] {
        assert!(
            load_theme(source).is_err(),
            "should be a load error: {source}"
        );
    }
}

/// A rich-text part keeps its `inherit` base through an export round
/// trip: the overlay lands on whatever sheet is in place where the
/// part is applied, not on a reset default sheet.
#[test]
fn rich_part_export_preserves_inherit_base() {
    let part = hephaestus::plot::theme::load_theme_part(
        "rich_text: { selectors: { strong: { color: accent } } }",
    )
    .unwrap();
    let yaml = hephaestus::plot::theme::export_theme_part(&part);
    assert!(!yaml.contains("base: default"), "{yaml}");
    let reloaded =
        hephaestus::plot::theme::load_theme_part(&yaml).unwrap_or_else(|e| panic!("{e}\n\n{yaml}"));
    // Over a theme whose sheet is customized, both parts overlay the
    // sheet in place — the customization survives.
    let custom =
        load_theme("extends: default\nrich_text: { selectors: { em: { color: accent } } }")
            .unwrap();
    assert_eq!(
        custom.merge(&reloaded),
        custom.merge(&part),
        "\n\nexported:\n{yaml}"
    );
}

/// A diff export against a base with a customized sheet spells
/// `base: inherit`, so loading it over that base keeps the base's
/// untouched selectors.
#[test]
fn rich_diff_export_overlays_the_extended_sheet() {
    let base =
        load_theme("extends: default\nrich_text: { selectors: { strong: { color: accent } } }")
            .unwrap();
    let theme = base.merge(
        &hephaestus::plot::theme::load_theme_part(
            "rich_text: { selectors: { em: { color: accent } } }",
        )
        .unwrap(),
    );
    let yaml = hephaestus::plot::theme::export_theme_diff(&theme, &base, "@base");
    assert!(yaml.contains("base: inherit"), "{yaml}");
    let base_yaml = hephaestus::plot::theme::export_theme(&base);
    let registry = |name: &str| (name == "base").then(|| ThemeSource::from(base_yaml.as_str()));
    let loaded =
        load_theme_with_resolver(&yaml, registry).unwrap_or_else(|e| panic!("{e}\n\n{yaml}"));
    let mut expected = theme.clone();
    quantize_anchors(&mut expected);
    assert_eq!(loaded, expected, "\n\nexported:\n{yaml}");
}

/// A palette name the `extends` base defines outranks a CSS keyword
/// of the same spelling — the reference stays symbolic and follows
/// the palette, rather than pinning the CSS color.
#[test]
fn inherited_palette_name_outranks_css_keyword() {
    let registry = |name: &str| match name {
        "base" => Some(ThemeSource::from(
            "extends: default\npalette: { named: { teal: \"#123456\" } }",
        )),
        _ => None,
    };
    let theme = load_theme_with_resolver(
        r#"extends: "@base"
text: { color: teal }"#,
        registry,
    )
    .unwrap();
    assert_eq!(theme.text.color, Some(ThemeColor::named("teal")));
}

/// `legend.direction` parses, applies, and re-exports; a concrete
/// value overrides the side-implied flow at draw time.
#[test]
fn legend_direction_round_trips() {
    use hephaestus::plot::theme::Direction;
    let theme = load_theme("extends: default\nplot: { legend: { direction: vertical } }").unwrap();
    assert_eq!(theme.plot.legend.direction, Direction::Vertical);
    let yaml = hephaestus::plot::theme::export_theme_diff(&theme, &Theme::default(), "@default");
    assert!(yaml.contains("direction: vertical"), "{yaml}");
    let bad = load_theme("plot: { legend: { direction: sideways } }");
    assert!(bad.is_err(), "an unknown direction must not load");
}

/// Removing a legend variant a base registers spells `none` in a
/// diff export, and loading the diff reproduces the removal.
#[test]
fn legend_variant_removal_round_trips() {
    let base =
        load_theme("extends: default\nplot: { legend_variants: { compact: { padding: 2pt } } }")
            .unwrap();
    let theme = base.merge(
        &hephaestus::plot::theme::load_theme_part("plot: { legend_variants: { compact: none } }")
            .unwrap(),
    );
    assert!(theme.plot.legend_variants.is_empty());
    let yaml = hephaestus::plot::theme::export_theme_diff(&theme, &base, "@base");
    assert!(yaml.contains("compact: none"), "{yaml}");
    let base_yaml = hephaestus::plot::theme::export_theme(&base);
    let registry = |name: &str| (name == "base").then(|| ThemeSource::from(base_yaml.as_str()));
    let loaded =
        load_theme_with_resolver(&yaml, registry).unwrap_or_else(|e| panic!("{e}\n\n{yaml}"));
    let mut expected = theme.clone();
    quantize_anchors(&mut expected);
    assert_eq!(loaded, expected, "\n\nexported:\n{yaml}");
}

/// A subtree `blank` leaves exemptions drawable — the spec's promise
/// that a `Set` deeper down wins over the blank above it. Exemptions
/// work at the leaf level and at the channel level alike.
#[test]
fn axis_blank_exemptions_survive() {
    let theme = load_theme(
        r##"
extends: default
plot:
  axis:
    blank: true
    x:
      bottom: { title: { size: 1x } }
"##,
    )
    .unwrap();
    assert!(theme.resolved_axis(0, 0).title.is_some(), "bottom title");
    assert!(theme.resolved_axis(0, 1).title.is_none(), "top title");
    assert!(theme.resolved_axis(1, 0).title.is_none(), "left title");

    // The channel-level spelling exempts both sides of the channel.
    let theme = load_theme(
        r##"
extends: default
plot:
  axis:
    blank: true
    x: { title: { size: 1x } }
"##,
    )
    .unwrap();
    assert!(theme.resolved_axis(0, 0).title.is_some(), "bottom title");
    assert!(theme.resolved_axis(0, 1).title.is_some(), "top title");
    assert!(theme.resolved_axis(1, 0).title.is_none(), "left title");
    // Non-exempt slots stay hidden even on the exempt channel.
    assert!(theme.resolved_axis(0, 0).line.is_none(), "bottom line");
}

/// A table-wide `blank` leaves a deeper exemption drawable: odd body
/// cells show their text while even rows and the stub stay hidden.
#[test]
fn table_blank_exemptions_survive() {
    use hephaestus::plot::table::TableCellKind;
    let theme = load_theme(
        r##"
extends: default
table:
  blank: true
  body:
    odd: { text: { color: ink } }
"##,
    )
    .unwrap();
    let odd = theme
        .table
        .resolved_cell(TableCellKind::Body { row: 0 }, 0, &theme);
    assert!(odd.text.is_some(), "odd body text draws");
    let even = theme
        .table
        .resolved_cell(TableCellKind::Body { row: 1 }, 0, &theme);
    assert!(even.text.is_none(), "even body text hidden");
    let stub = theme
        .table
        .resolved_cell(TableCellKind::Stub { row: 1 }, 0, &theme);
    assert!(stub.text.is_none(), "stub text hidden");

    // A rules exemption boxes the exempted region.
    let theme = load_theme(
        r##"
extends: default
table:
  blank: true
  rules:
    body: { frame: { color: ink, width: 1pt } }
"##,
    )
    .unwrap();
    use hephaestus::plot::theme::table::{FrameSide, RulePosition, RuleRegion};
    let frame = theme.table.resolved_rule(
        RulePosition::Frame(RuleRegion::Body, FrameSide::Top),
        &theme,
    );
    assert!(frame.is_some(), "body frame draws");
    let header = theme.table.resolved_rule(
        RulePosition::Frame(RuleRegion::Header, FrameSide::Top),
        &theme,
    );
    assert!(header.is_none(), "header frame hidden");
}

/// Deeply nested expressions are a clean load error, never a stack
/// overflow — the grammars cap their recursion depth.
#[test]
fn deeply_nested_expressions_error_not_crash() {
    let color = format!(
        "title: {{ color: \"{}ink{}\" }}",
        "alpha(".repeat(500),
        ", 0.5)".repeat(500)
    );
    let err = load_theme(&color).unwrap_err();
    assert!(err.to_string().contains("nested too deeply"), "{err}");
    let length = format!(
        "text: {{ size: \"{}1pt{}\" }}",
        "(".repeat(500),
        ")".repeat(500)
    );
    let err = load_theme(&length).unwrap_err();
    assert!(err.to_string().contains("nested too deeply"), "{err}");
}

/// `api_version` follows the spec's MAJOR[.MINOR] rule: `hep/v1` and
/// `hep/v1.0` load; a newer minor, a different major, and a malformed
/// string are rejected up front.
#[test]
fn api_version_major_minor_rule() {
    assert!(hephaestus::plot::theme::load_theme_part("api_version: hep/v1").is_ok());
    assert!(hephaestus::plot::theme::load_theme_part("api_version: hep/v1.0").is_ok());
    for bad in ["hep/v1.1", "hep/v2", "hep/v1.x", "v1", "1.0"] {
        let err = load_theme(&format!("api_version: {bad}")).unwrap_err();
        assert!(
            err.to_string().contains("unsupported api_version"),
            "{bad}: {err}"
        );
    }
}

/// Keys that say the same thing twice — channel aliases, and a
/// per-side shorthand beside an explicit side — are load errors, not
/// silent last-wins.
#[test]
fn conflicting_keys_error() {
    for source in [
        "plot: { axis: { x: {}, theta: {} } }",
        "plot: { axis: { y: {}, radius: {} } }",
        "plot: { strip: { background: { x: {}, theta: {} } } }",
        "plot: { panel: { grid: { major: { x: blank, theta: blank } } } }",
        "plot: { panel: { border: { sides: { width: 0, bottom: { width: 2pt } } } } }",
        "plot: { panel: { border: { sides: { style: double, top: { style: single } } } } }",
    ] {
        assert!(
            load_theme(source).is_err(),
            "should be a load error: {source}"
        );
    }
}

/// Error quality: paths have no leading dot at the root, an empty
/// file says so, a near-miss selector suggests the reserved name,
/// rich-text fields reject the `none` reset they don't support, and
/// a `blank: true` map form works on legend variants.
#[test]
fn error_message_quality() {
    let err = load_theme("plot: { panle: {} }").unwrap_err();
    assert!(err.to_string().starts_with("plot:"), "{err}");

    let err = load_theme("# nothing here\n").unwrap_err();
    assert!(err.to_string().contains("empty"), "{err}");

    let err = load_theme("rich_text: { selectors: { strogn: {} } }").unwrap_err();
    assert!(err.to_string().contains("did you mean `strong`"), "{err}");

    let err = load_theme("rich_text: { selectors: { strong: { color: none } } }").unwrap_err();
    assert!(err.to_string().contains("no reset spelling"), "{err}");

    // Custom selectors far from any reserved name stay legal.
    assert!(hephaestus::plot::theme::load_theme_part(
        "rich_text: { selectors: { \"#warning\": { color: accent } } }"
    )
    .is_ok());

    // The map form of `blank` works on a legend variant, like
    // `plot.legend` itself.
    let theme =
        load_theme("extends: default\nplot: { legend_variants: { v: { blank: true } } }").unwrap();
    let variant = &theme.plot.legend_variants["v"];
    assert!(variant.title.is_blank());
}

/// A parent's selector removal composes with a child's redefinition:
/// the child wins; an untouched removal composes through.
#[test]
fn part_rich_removal_then_redefinition_composes() {
    let dir = std::env::temp_dir().join(format!("heph-theme-yaml-rich-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("base.yaml"),
        "rich_text: { selectors: { h1: none, h2: none } }\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("child.yaml"),
        "extends: base.yaml\nrich_text: { selectors: { h1: { size: 2em } } }\n",
    )
    .unwrap();

    let part = hephaestus::plot::theme::load_theme_part_file(dir.join("child.yaml")).unwrap();
    let sheet = part.rich_text.unwrap();
    assert!(
        sheet.entries.get("h1").unwrap().is_some(),
        "child redefines"
    );
    assert!(sheet.entries.get("h2").unwrap().is_none(), "removal stands");

    std::fs::remove_dir_all(&dir).ok();
}
