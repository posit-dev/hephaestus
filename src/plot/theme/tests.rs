//! Unit tests for the theme module's resolution semantics.

#![cfg(test)]

use super::*;
use crate::color::rgb;

#[test]
fn theme_color_resolves_palette_anchors() {
    let p = Palette::new(rgb(1.0, 0.0, 0.0), rgb(0.0, 1.0, 0.0), rgb(0.0, 0.0, 1.0));
    assert_eq!(ThemeColor::Paper.resolve(&p), p.paper);
    assert_eq!(ThemeColor::Ink.resolve(&p), p.ink);
    assert_eq!(ThemeColor::Accent.resolve(&p), p.accent);
}

#[test]
fn named_colors_resolve_through_the_palette_map() {
    let mut p = Palette::default();
    // The default ramp: "panel" is the grey92 mix.
    let panel = ThemeColor::named("panel").resolve(&p);
    let grey92 = ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, 0.08).resolve(&p);
    assert_eq!(panel, grey92);

    // Redefining the level moves every reference.
    p.set_named(
        "panel",
        ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, 0.2),
    );
    let moved = ThemeColor::named("panel").resolve(&p);
    assert_eq!(
        moved,
        ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, 0.2).resolve(&p)
    );

    // A named color may reference another named color.
    p.set_named("panel_border", ThemeColor::named("panel"));
    assert_eq!(ThemeColor::named("panel_border").resolve(&p), moved);

    // An unknown name resolves to ink.
    assert_eq!(ThemeColor::named("no_such_color").resolve(&p), p.ink);

    // A reference cycle terminates and resolves to ink.
    p.set_named("loop_a", ThemeColor::named("loop_b"));
    p.set_named("loop_b", ThemeColor::named("loop_a"));
    assert_eq!(ThemeColor::named("loop_a").resolve(&p), p.ink);
}

#[test]
fn theme_color_mix_is_linear_in_t() {
    let p = Palette::new(rgb(0.0, 0.0, 0.0), rgb(1.0, 1.0, 1.0), rgb(0.0, 0.0, 0.0));
    let mid = ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, 0.5).resolve(&p);
    let [r, g, b, _] = mid.components;
    assert!((r - 0.5).abs() < 1e-6);
    assert!((g - 0.5).abs() < 1e-6);
    assert!((b - 0.5).abs() < 1e-6);
}

#[test]
fn theme_invert_swaps_paper_and_ink() {
    let t = Theme::default();
    let paper = t.palette.paper;
    let ink = t.palette.ink;
    let inv = t.invert();
    assert_eq!(inv.palette.paper, ink);
    assert_eq!(inv.palette.ink, paper);
}

#[test]
fn length_resolve_handles_abs_and_rel() {
    let d = crate::plot::theme::LengthAnchors::DEFAULT;
    assert_eq!(Length::Abs(8.0).resolve(11.0, d), 8.0);
    assert_eq!(Length::Rel(1.5).resolve(11.0, d), 16.5);
    assert_eq!(Length::Rel(0.5).resolve(20.0, d), 10.0);
    // Anchored lengths read the anchors, not the parent.
    use crate::plot::theme::LengthAnchor;
    assert_eq!(
        Length::Anchored(LengthAnchor::TextSize, 0.5).resolve(99.0, d),
        5.5
    );
    let custom = crate::plot::theme::LengthAnchors {
        text_size_pt: 20.0,
        ..d
    };
    assert_eq!(
        Length::Anchored(LengthAnchor::TextSize, 0.5).resolve(99.0, custom),
        10.0
    );
}

#[test]
fn element_cascade_walks_inherit_to_parent() {
    let parent = TextElement::default();
    let leaf: Element<TextElement> = Element::Inherit;
    assert!(std::ptr::eq(leaf.cascade(Some(&parent)).unwrap(), &parent));
}

#[test]
fn element_cascade_blank_shortcircuits_to_none() {
    let parent = TextElement::default();
    let leaf: Element<TextElement> = Element::Blank;
    assert!(leaf.cascade(Some(&parent)).is_none());
}

#[test]
fn element_cascade_set_wins_over_parent() {
    let parent = TextElement::default();
    let mine = TextElement::default();
    let leaf: Element<TextElement> = Element::Set(mine.clone());
    let resolved = leaf.cascade(Some(&parent)).unwrap();
    // Set wins — the returned reference is to the leaf's value,
    // not the parent.
    assert!(!std::ptr::eq(resolved, &parent));
}

#[test]
fn per_channel_resolves_by_channel_then_root() {
    let mut pc = PerChannel::new(LineElement {
        linewidth_pt: Some(Length::Abs(1.0)),
        ..LineElement::default()
    });
    let override_line = LineElement {
        linewidth_pt: Some(Length::Abs(2.0)),
        ..LineElement::default()
    };
    pc.by_channel[1] = Element::Set(override_line.clone());

    let ch0 = pc.resolve(0).unwrap();
    let ch1 = pc.resolve(1).unwrap();
    assert_eq!(ch0.linewidth_pt, Some(Length::Abs(1.0))); // from root
    assert_eq!(ch1.linewidth_pt, Some(Length::Abs(2.0))); // from override
}

#[test]
fn per_channel_blank_overrides_root() {
    let mut pc = PerChannel::new(LineElement {
        linewidth_pt: Some(Length::Abs(1.0)),
        ..LineElement::default()
    });
    pc.by_channel[0] = Element::Blank;

    assert!(pc.resolve(0).is_none()); // Blank short-circuits
    assert!(pc.resolve(1).is_some()); // other channel still uses root
}

#[test]
fn sided_resolves_most_specific_first() {
    let mut s = Sided::new(RectElement {
        linewidth_pt: Some(Length::Abs(1.0)),
        ..RectElement::default()
    });
    let ch_override = RectElement {
        linewidth_pt: Some(Length::Abs(2.0)),
        ..RectElement::default()
    };
    let side_override = RectElement {
        linewidth_pt: Some(Length::Abs(3.0)),
        ..RectElement::default()
    };
    s.by_channel[0] = Element::Set(ch_override);
    s.by_channel_side[0][1] = Element::Set(side_override);

    let r00 = s.resolve(0, 0).unwrap();
    let r01 = s.resolve(0, 1).unwrap();
    let r10 = s.resolve(1, 0).unwrap();

    assert_eq!(r00.linewidth_pt, Some(Length::Abs(2.0))); // from by_channel
    assert_eq!(r01.linewidth_pt, Some(Length::Abs(3.0))); // from by_channel_side
    assert_eq!(r10.linewidth_pt, Some(Length::Abs(1.0))); // from root
}

#[test]
fn per_axis_resolves_per_field() {
    let mut axis = PerAxis::new(axis_concrete_defaults());
    axis.by_channel[0].tick_length = Some(Length::Abs(8.0));
    axis.by_channel_side[1][1].tick_gap = Some(Length::Abs(5.0));

    let r00 = axis.resolve(0, 0);
    let r11 = axis.resolve(1, 1);

    assert_eq!(r00.tick_length, Length::Abs(8.0)); // channel-0 override
    assert_eq!(r00.tick_gap, axis.all.tick_gap.unwrap()); // unset — falls to root
    assert_eq!(r11.tick_gap, Length::Abs(5.0)); // (ch1, side1) override
    assert_eq!(r11.tick_length, axis.all.tick_length.unwrap()); // unset — root
}

#[test]
fn per_axis_cascades_label_location_per_field() {
    use crate::plot::theme::TitleLocation;

    let mut axis = PerAxis::new(axis_concrete_defaults());
    assert_eq!(axis.resolve(0, 0).label_location, TitleLocation::Outside);

    axis.by_channel[0].label_location = Some(TitleLocation::Inside);
    axis.by_channel_side[1][1].label_location = Some(TitleLocation::Inside);

    assert_eq!(axis.resolve(0, 0).label_location, TitleLocation::Inside); // channel
    assert_eq!(axis.resolve(0, 1).label_location, TitleLocation::Inside); // channel
    assert_eq!(axis.resolve(1, 0).label_location, TitleLocation::Outside); // root
    assert_eq!(axis.resolve(1, 1).label_location, TitleLocation::Inside); // side
}

#[test]
fn palette_part_merges_additively_over_the_base() {
    let base = Theme::default();
    let part = ThemePart {
        palette: Some(PalettePart {
            accent: Some(rgb(0.9, 0.1, 0.2)),
            named: [
                // Insert a new entry.
                (
                    "brand".to_string(),
                    Some(ThemeColor::Fixed(rgb(0.1, 0.2, 0.3))),
                ),
                // Replace a ramp level.
                (
                    "panel".to_string(),
                    Some(ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, 0.3)),
                ),
                // Remove a ramp level.
                ("strip".to_string(), None),
            ]
            .into_iter()
            .collect(),
            ..PalettePart::default()
        }),
        ..ThemePart::default()
    };

    let merged = base.merge(&part);
    // Anchors merge individually: accent moved, paper and ink did not.
    assert_eq!(merged.palette.accent, rgb(0.9, 0.1, 0.2));
    assert_eq!(merged.palette.paper, base.palette.paper);
    assert_eq!(merged.palette.ink, base.palette.ink);
    // Named entries merge per entry: inserted, replaced, removed.
    assert_eq!(
        ThemeColor::named("brand").resolve(&merged.palette),
        rgb(0.1, 0.2, 0.3)
    );
    assert_eq!(
        ThemeColor::named("panel").resolve(&merged.palette),
        ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, 0.3).resolve(&merged.palette)
    );
    assert!(!merged.palette.named.contains_key("strip"));
    // Untouched entries survive — the ramp was not restated.
    assert!(merged.palette.named.contains_key("tick"));
    // A removed name falls back to ink at resolve time.
    assert_eq!(
        ThemeColor::named("strip").resolve(&merged.palette),
        merged.palette.ink
    );
}

#[test]
fn margin_part_cascades_per_side() {
    let child = MarginPart {
        bottom: Some(Length::Abs(5.0)),
        ..MarginPart::default()
    };
    let parent = MarginPart::new(
        Length::Abs(1.0),
        Length::Abs(2.0),
        Length::Abs(3.0),
        Length::Abs(4.0),
    );
    // The child's set side wins; unset sides keep the parent's.
    assert_eq!(
        child.cascade(&parent).collapse(Margin::ZERO),
        Margin::new(
            Length::Abs(1.0),
            Length::Abs(2.0),
            Length::Abs(5.0),
            Length::Abs(4.0),
        )
    );

    // TextElement cascade merges margins per side, not wholesale.
    let parent_el = TextElement {
        margin: Some(parent),
        ..TextElement::default()
    };
    let child_el = TextElement {
        margin: Some(child),
        ..TextElement::default()
    };
    assert_eq!(
        child_el.cascade(&parent_el).margin,
        Some(child.cascade(&parent))
    );
}

#[test]
fn theme_part_margin_merges_per_side_over_the_root() {
    let base = Theme {
        margin: Margin::all(Length::Abs(10.0)),
        ..Theme::default()
    };
    let part = ThemePart {
        margin: Some(MarginPart {
            top: Some(Length::Abs(2.0)),
            ..MarginPart::default()
        }),
        ..ThemePart::default()
    };
    let merged = base.merge(&part);
    assert_eq!(
        merged.margin,
        Margin::new(
            Length::Abs(2.0),
            Length::Abs(10.0),
            Length::Abs(10.0),
            Length::Abs(10.0),
        )
    );
}

#[test]
fn table_theme_part_padding_merges_per_side() {
    let base = Theme::default();
    let base_padding = base.table.cell_padding;
    let part = ThemePart {
        table: Some(crate::plot::theme::TableThemePart {
            cell_padding: Some(MarginPart {
                left: Some(Length::Abs(9.0)),
                ..MarginPart::default()
            }),
            ..crate::plot::theme::TableThemePart::default()
        }),
        ..ThemePart::default()
    };
    let merged = base.merge(&part);
    assert_eq!(merged.table.cell_padding.left, Length::Abs(9.0));
    assert_eq!(merged.table.cell_padding.top, base_padding.top);
    assert_eq!(merged.table.cell_padding.right, base_padding.right);
    assert_eq!(merged.table.cell_padding.bottom, base_padding.bottom);
}

#[test]
fn theme_part_merge_replaces_set_fields() {
    let base = Theme::default();
    let part = ThemePart {
        plot: Some(crate::plot::theme::PlotThemePart {
            legend_spacing: Some(Length::Abs(20.0)),
            ..crate::plot::theme::PlotThemePart::default()
        }),
        ..ThemePart::default()
    };

    let merged = base.merge(&part);
    assert_eq!(merged.plot.legend_spacing, Length::Abs(20.0));
    // Other fields untouched.
    assert_eq!(merged.palette, base.palette);
}

#[test]
fn theme_part_merge_replaces_table_fields() {
    let base = Theme::default();
    let part = ThemePart {
        table: Some(crate::plot::theme::TableThemePart {
            spanner_gap: Some(Length::Abs(12.0)),
            ..crate::plot::theme::TableThemePart::default()
        }),
        ..ThemePart::default()
    };

    let merged = base.merge(&part);
    assert_eq!(merged.table.spanner_gap, Length::Abs(12.0));
    // Other table fields untouched.
    assert_eq!(merged.table.rules, base.table.rules);
    assert_eq!(merged.table.cell_padding, base.table.cell_padding);
}

#[test]
fn theme_part_merges_legend_variants_additively() {
    let base = Theme::default().with_legend_variant("a", LegendTheme::default());
    let mut variants = std::collections::HashMap::new();
    variants.insert(
        "b".to_string(),
        crate::plot::theme::LegendThemePart::default(),
    );
    let part = ThemePart {
        plot: Some(crate::plot::theme::PlotThemePart {
            legend_variants: variants,
            ..crate::plot::theme::PlotThemePart::default()
        }),
        ..ThemePart::default()
    };

    let merged = base.merge(&part);
    assert!(merged.plot.legend_variants.contains_key("a"));
    assert!(merged.plot.legend_variants.contains_key("b"));
}

#[test]
fn font_spec_cascade_per_field() {
    let parent = FontSpec {
        family: Some(FontFamily::SansSerif),
        weight: Some(FontWeight::REGULAR),
        ..FontSpec::default()
    };
    let child = FontSpec {
        weight: Some(FontWeight::BOLD),
        ..FontSpec::default()
    };
    let merged = parent.cascade(&child);
    // Family inherits from parent (child didn't set it).
    assert!(matches!(merged.family, Some(FontFamily::SansSerif)));
    // Weight overridden by child.
    assert_eq!(merged.weight, Some(FontWeight::BOLD));
}

#[test]
fn rotation_along_across_resolve_against_baseline() {
    // Cartesian Bottom axis baseline points east (0°): Along = 0°,
    // Across = 90°.
    assert_eq!(Rotation::Along.resolve(0.0), 0.0);
    assert_eq!(Rotation::Across.resolve(0.0), 90.0);
    // Cartesian Left axis baseline points north (90°): Along = 90°
    // (text reads up the axis), Across = 180°.
    assert_eq!(Rotation::Along.resolve(90.0), 90.0);
    assert_eq!(Rotation::Across.resolve(90.0), 180.0);
    // Polar angular tick at 45° follows tangent 45°: Along = 45°,
    // Across = 135° (radial-outward direction).
    assert_eq!(Rotation::Along.resolve(45.0), 45.0);
    assert_eq!(Rotation::Across.resolve(45.0), 135.0);
    // Absolute Degrees pass through regardless of baseline.
    assert_eq!(Rotation::Degrees(30.0).resolve(0.0), 30.0);
    assert_eq!(Rotation::Degrees(30.0).resolve(90.0), 30.0);
}

#[test]
fn direction_auto_resolves_from_side() {
    use crate::scales::chrome::{Anchor, LegendSide};
    // Auto → Horizontal for Top / Bottom; Vertical for Left / Right
    // and InPanel.
    assert_eq!(
        Direction::Auto.resolve(LegendSide::Top),
        ResolvedDirection::Horizontal
    );
    assert_eq!(
        Direction::Auto.resolve(LegendSide::Bottom),
        ResolvedDirection::Horizontal
    );
    assert_eq!(
        Direction::Auto.resolve(LegendSide::Left),
        ResolvedDirection::Vertical
    );
    assert_eq!(
        Direction::Auto.resolve(LegendSide::Right),
        ResolvedDirection::Vertical
    );
    assert_eq!(
        Direction::Auto.resolve(LegendSide::InPanel {
            anchor: Anchor::TopRight,
            inset_pt: 4.0
        }),
        ResolvedDirection::Vertical
    );
    // Explicit variants pass through regardless of side.
    assert_eq!(
        Direction::Horizontal.resolve(LegendSide::Right),
        ResolvedDirection::Horizontal
    );
    assert_eq!(
        Direction::Vertical.resolve(LegendSide::Top),
        ResolvedDirection::Vertical
    );
}

#[test]
fn themed_grid_dash_pattern_reaches_stroke() {
    // theme.plot.panel_grid_major with a dashed linetype produces a
    // non-empty `Stroke::dash_pattern` on the chrome-built stroke,
    // proving linetype actually wires through to the renderer.
    use crate::plot::chrome::linear_axis::stroke_from_line_element;
    use crate::scales::value::LinetypeStep;
    use std::sync::Arc;

    let element = LineElement {
        linewidth_pt: Some(Length::Abs(1.0)),
        linetype: Some(Arc::from([LinetypeStep::Dash(4.0), LinetypeStep::Gap(2.0)])),
        ..LineElement::default()
    };
    let stroke =
        stroke_from_line_element(&element, 96.0, crate::plot::theme::LengthAnchors::DEFAULT);
    assert!(
        !stroke.dash_pattern.is_empty(),
        "dashed LineElement must produce a non-empty stroke dash pattern"
    );
    assert_eq!(stroke.dash_pattern.len(), 2);
}

#[test]
fn font_features_merge_by_tag() {
    let parent = FontSpec {
        features: vec![FontFeature::new(*b"liga", 1), FontFeature::new(*b"kern", 1)],
        ..FontSpec::default()
    };
    let child = FontSpec {
        features: vec![
            FontFeature::new(*b"kern", 0), // override
            FontFeature::new(*b"ss01", 1), // new
        ],
        ..FontSpec::default()
    };
    let merged = parent.cascade(&child);
    let kern = merged.features.iter().find(|f| f.tag == *b"kern").unwrap();
    assert_eq!(kern.value, 0); // child wins for same tag
    assert!(merged.features.iter().any(|f| f.tag == *b"liga")); // parent kept
    assert!(merged.features.iter().any(|f| f.tag == *b"ss01")); // child added
}

#[test]
fn text_element_cascade_merges_outline_fields_independently() {
    let parent = TextElement {
        text_stroke: Some(ThemeColor::Ink),
        text_linewidth_pt: Some(Length::Abs(2.0)),
        ..TextElement::default()
    };

    // Child sets only the width: the parent's outline color survives.
    let child_width = TextElement {
        text_linewidth_pt: Some(Length::Abs(0.5)),
        ..TextElement::default()
    };
    let merged = child_width.cascade(&parent);
    assert_eq!(merged.text_stroke, Some(ThemeColor::Ink));
    assert_eq!(merged.text_linewidth_pt, Some(Length::Abs(0.5)));

    // Child sets only the color: the parent's width survives.
    let child_color = TextElement {
        text_stroke: Some(ThemeColor::Accent),
        ..TextElement::default()
    };
    let merged = child_color.cascade(&parent);
    assert_eq!(merged.text_stroke, Some(ThemeColor::Accent));
    assert_eq!(merged.text_linewidth_pt, Some(Length::Abs(2.0)));
}

#[test]
fn rect_element_per_side_border_fields_fall_back_to_the_scalars() {
    use std::sync::Arc;
    let el = RectElement {
        color: Some(ThemeColor::Ink),
        linewidth_pt: Some(Length::Abs(1.0)),
        linetype: Some(Arc::from([])),
        border_widths_pt: Some([Some(Length::Abs(2.0)), None, None, None]),
        border_colors: Some([Some(ThemeColor::Accent), None, None, None]),
        border_linetypes: None,
        ..RectElement::default()
    };
    assert_eq!(el.side_widths_pt()[0], Some(Length::Abs(2.0)));
    assert_eq!(el.side_widths_pt()[1], Some(Length::Abs(1.0)));
    assert_eq!(el.side_colors()[0], Some(ThemeColor::Accent));
    assert_eq!(el.side_colors()[3], Some(ThemeColor::Ink));
    assert!(el.side_linetypes().iter().all(|l| l.is_some()));
}

#[test]
fn rect_element_cascade_reanchors_per_side_fields_on_a_child_scalar() {
    // The parent zeroes a side and colors another; a child that sets
    // its own scalar color resolves its `None` sides against that
    // color, not against the parent's per-side colors — but a child
    // without a scalar inherits the parent's sides.
    let parent = RectElement {
        color: Some(ThemeColor::Ink),
        border_colors: Some([
            Some(ThemeColor::Accent),
            Some(ThemeColor::Paper),
            None,
            None,
        ]),
        ..RectElement::default()
    };
    let child_scalar = RectElement {
        color: Some(ThemeColor::Fixed(crate::color::Color::WHITE)),
        border_colors: Some([None, Some(ThemeColor::Ink), None, None]),
        ..RectElement::default()
    };
    let merged = child_scalar.cascade(&parent);
    assert_eq!(
        merged.side_colors(),
        [
            Some(ThemeColor::Fixed(crate::color::Color::WHITE)),
            Some(ThemeColor::Ink),
            Some(ThemeColor::Fixed(crate::color::Color::WHITE)),
            Some(ThemeColor::Fixed(crate::color::Color::WHITE)),
        ]
    );

    let child_quiet = RectElement {
        border_colors: Some([None, Some(ThemeColor::Ink), None, None]),
        ..RectElement::default()
    };
    let merged = child_quiet.cascade(&parent);
    assert_eq!(
        merged.side_colors(),
        [
            Some(ThemeColor::Accent),
            Some(ThemeColor::Ink),
            Some(ThemeColor::Ink),
            Some(ThemeColor::Ink),
        ]
    );

    // A child that sets only scalars, with no per-side arrays of its
    // own, re-anchors too: every side takes the child's scalar, none
    // the parent's per-side values.
    let white = ThemeColor::Fixed(crate::color::Color::WHITE);
    let parent = RectElement {
        color: Some(ThemeColor::Ink),
        linewidth_pt: Some(Length::Abs(1.0)),
        linetype: Some(std::sync::Arc::from([])),
        style: Some(LineStyle::Single),
        border_colors: Some([Some(ThemeColor::Accent), None, None, None]),
        border_widths_pt: Some([Some(Length::Abs(0.0)), None, None, None]),
        border_linetypes: Some([Some(std::sync::Arc::from([])), None, None, None]),
        border_styles: Some([Some(LineStyle::Double), None, None, None]),
        ..RectElement::default()
    };
    let dashed = crate::linetype::dashed();
    let child_scalars = RectElement {
        color: Some(white.clone()),
        linewidth_pt: Some(Length::Abs(2.0)),
        linetype: Some(dashed.clone()),
        style: Some(LineStyle::Double),
        ..RectElement::default()
    };
    let merged = child_scalars.cascade(&parent);
    assert_eq!(
        merged.side_colors(),
        std::array::from_fn(|_| Some(white.clone()))
    );
    assert_eq!(merged.side_widths_pt(), [Some(Length::Abs(2.0)); 4]);
    assert_eq!(
        merged.side_linetypes(),
        std::array::from_fn(|_| Some(dashed.clone()))
    );
    assert_eq!(merged.side_styles(), [Some(LineStyle::Double); 4]);

    // A child setting neither scalars nor arrays keeps the parent's
    // per-side values.
    let merged = RectElement::default().cascade(&parent);
    assert_eq!(merged.border_colors, parent.border_colors);
    assert_eq!(merged.border_widths_pt, parent.border_widths_pt);
    assert_eq!(merged.border_linetypes, parent.border_linetypes);
    assert_eq!(merged.border_styles, parent.border_styles);
}

#[test]
fn text_concrete_defaults_leaves_text_stroke_unset() {
    let d = text_concrete_defaults();
    // `None` is the terminal "fill only" value — a concrete color here
    // would outline every string in the figure.
    assert!(d.text_stroke.is_none());
    // The width, by contrast, has a concrete fallback so a resolved
    // outline color always has a pen to draw with.
    assert_eq!(d.text_linewidth_pt, Some(Length::Abs(DEFAULT_LINEWIDTH_PT)));
}

#[test]
fn bw_table_rules_halve_and_recolor() {
    use crate::plot::theme::{FrameSide, InteriorOrientation, RulePosition, RuleRegion};

    let theme = Theme::bw();
    let interior = theme
        .table
        .resolved_rule(
            RulePosition::Interior(RuleRegion::Body, InteriorOrientation::Horizontal),
            &theme,
        )
        .expect("bw draws a body interior rule");
    assert_eq!(interior.linewidth_pt, Length::Abs(0.25));
    assert_eq!(interior.color, ThemeColor::named("tick"));

    // The default body frame is sideless, and bw keeps it so: no rule
    // closes the body box. (Only classic() sets one, its top and
    // bottom.)
    let frame = theme
        .table
        .resolved_rule(
            RulePosition::Frame(RuleRegion::Body, FrameSide::Bottom),
            &theme,
        )
        .expect("the body frame resolves");
    assert_eq!(frame.linewidth_pt, Length::Abs(0.0));

    // The spanner underline joins the other rules' color and width.
    let spanner = theme
        .table
        .resolved_cell(crate::plot::TableCellKind::Spanner, 0, &theme)
        .background
        .expect("bw draws a spanner underline");
    assert_eq!(
        spanner.border_widths_pt.as_ref().map(|w| w[2]),
        Some(Some(Length::Abs(0.75)))
    );
    assert_eq!(spanner.color, Some(ThemeColor::named("tick")));
}
