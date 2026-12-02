//! Pre-built themes — `Theme::default()` / `dark()` / `minimal()` /
//! `classic()` / `bw()` / `void()`.
//!
//! Every variant starts from `Theme::default()` (ggplot2's
//! `theme_grey`) and restates the matching ggplot2 theme's element
//! overrides: ggplot2's `col_mix(ink, paper, x)` becomes
//! `mix(Paper, Ink, 1 - x)` and its `base_line_size` is 11/22 =
//! 0.5pt. The table follows suit: every variant's table derives from
//! `TableTheme::default()`, which reads the palette's named grey
//! ramp, and is adjusted exactly the way the variant adjusts its
//! plot — `dark()` needs no table edits at all, since its restated
//! ramp levels carry the table's panel, strip and grid references
//! with the plot's.

use super::cascade::PerChannel;
use super::element::{Element, LineElement, RectElement};
use super::length::{Length, Margin};
use super::palette::{Palette, ThemeColor};
use super::theme::Theme;
use crate::color::Color;

impl Theme {
    /// Grey panel on a white canvas — **not** an inverted theme.
    /// Mirrors ggplot2's `theme_dark()`: a grey50 panel fill, darker
    /// grey42 grid lines at half width, grey20 ticks at half width,
    /// and a near-black strip with grey90 text; text, titles and the
    /// plot canvas stay as in `theme_grey`. For a palette-inverted
    /// theme instead, use [`Theme::invert`].
    #[allow(clippy::field_reassign_with_default)]
    pub fn dark() -> Self {
        let mut t = Theme::default();
        // theme_dark is theme_grey with different grey levels: restate
        // the named ramp and every element referencing it follows.
        let grey = |t_| ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, t_);
        t.palette.set_named("panel", grey(0.501));
        t.palette.set_named("grid", grey(0.58));
        t.palette.set_named("strip", grey(0.85));
        t.palette.set_named("strip_text", grey(0.101));
        // The grid and ticks are drawn at half the default width.
        if let Element::Set(line) = &mut t.plot.panel_grid_major.all {
            line.linewidth_pt = Some(Length::Abs(0.25));
        }
        if let Element::Set(line) = &mut t.plot.panel_grid_minor.all {
            line.linewidth_pt = Some(Length::Abs(0.125));
        }
        for ticks in [&mut t.plot.axis.all.ticks, &mut t.plot.axis.all.ticks_minor] {
            if let Element::Set(line) = ticks {
                line.linewidth_pt = Some(Length::Abs(0.25));
            }
        }
        // Keys lose the grey92 swatch: outside theme_grey ggplot2's
        // legend key is paper-filled.
        if let Element::Set(frame) = &mut t.plot.legend.key.frame {
            frame.fill = Some(ThemeColor::Paper);
        }
        // No table edits: the default table reads the same named
        // levels, so its body, rules, row groups and summaries follow
        // the restated ramp on their own.
        t
    }

    /// White panel with a grey20 border, grey92 grid lines, and a
    /// bordered grey85 strip. Mirrors ggplot2's `theme_bw()`.
    #[allow(clippy::field_reassign_with_default)]
    pub fn bw() -> Self {
        let mut t = Theme::default();
        // The border is the tick marks' grey, the grid the panel's:
        // reference the named levels rather than restating them.
        let grey20 = || ThemeColor::named("tick");
        let grey92 = || ThemeColor::named("panel");
        t.plot.panel_background = Element::Set(RectElement {
            fill: Some(ThemeColor::Paper),
            color: None,
            linewidth_pt: Some(Length::Abs(0.0)),
            ..RectElement::default()
        });
        t.plot.panel_border = Element::Set(RectElement {
            fill: None,
            color: Some(grey20()),
            linewidth_pt: Some(Length::Abs(0.5)),
            ..RectElement::default()
        });
        // Grid color matches the panel fill's contrast in theme_grey;
        // widths stay at the default 0.5 / 0.25.
        if let Element::Set(line) = &mut t.plot.panel_grid_major.all {
            line.color = Some(grey92());
        }
        if let Element::Set(line) = &mut t.plot.panel_grid_minor.all {
            line.color = Some(grey92());
        }
        // Strip keeps the grey85 fill and picks up the panel's border.
        if let Element::Set(rect) = &mut t.plot.strip_background.all {
            rect.color = Some(grey20());
            rect.linewidth_pt = Some(Length::Abs(0.5));
        }
        // Keys lose the grey92 swatch: ggplot2's `legend.key` is
        // paper-filled in theme_bw.
        if let Element::Set(frame) = &mut t.plot.legend.key.frame {
            frame.fill = Some(ThemeColor::Paper);
        }
        // The table follows the panel: body cells drop the grey92
        // fill to paper, and every rule — the grid-referencing ones
        // and the spanner underline alike — repoints at `tick`, the
        // panel border's grey20, at the border's width: the rules
        // frame the table the way the border frames the panel. The
        // strip-colored fills — the row-group bands — stay, since bw
        // keeps the grey85 strip. The summary fill goes with the
        // body's: blanked rather than re-papered, which also vetoes
        // the grand summary's (it inherits through `summary`).
        if let Element::Set(rect) = &mut t.table.body.all.background {
            rect.fill = Some(ThemeColor::Paper);
        }
        t.table.summary.background = Element::Blank;
        recolor_grid_rules(&mut t.table, grey20());
        if let Element::Set(rect) = &mut t.table.heading.spanner.background {
            rect.color = Some(grey20());
        }
        scale_rule_widths(&mut t.table, 0.5);
        // The body interior is the table's minor grid, so it takes
        // ggplot2's minor width (half of major) rather than the
        // across-the-board halving: at 96dpi the difference between
        // 0.375pt and 0.75pt hairlines is sub-pixel and doesn't
        // read.
        if let Element::Set(line) = &mut t.table.rules.body.horizontal {
            line.linewidth_pt = Some(Length::Abs(0.25));
        }
        // The grand summary's box keeps its marking weight against
        // the halving: the panel border's grey20 at twice the halved
        // width.
        if let Element::Set(rect) = &mut t.table.rules.grand_summary.frame {
            rect.border_widths_pt =
                Some([Some(Length::Abs(1.5)), None, Some(Length::Abs(1.5)), None]);
            rect.border_colors = Some([Some(grey20()), None, Some(grey20()), None]);
        }
        t
    }

    /// `bw()` with most chrome removed: no panel fill, border or
    /// ticks, no strip background, no legend key swatches — just the
    /// grey92 grid on the paper canvas. Mirrors ggplot2's
    /// `theme_minimal()`.
    pub fn minimal() -> Self {
        let mut t = Theme::bw();
        t.plot.panel_background = Element::Blank;
        t.plot.panel_border = Element::Blank;
        t.plot.strip_background.all = Element::Blank;
        t.plot.axis.all.ticks = Element::Blank;
        t.plot.axis.all.ticks_minor = Element::Blank;
        t.plot.legend.key.frame = Element::Blank;
        // The table loses its fills with the panel's: body and
        // row-group cells go transparent (bw already blanks the
        // summary's), and the spanner underline joins the blanked
        // strip background. The rules
        // stay but drop bw's border grey for the grid's grey92 — the
        // grid is the one chrome minimal keeps, and there is no
        // border to echo.
        recolor_grid_rules(&mut t.table, ThemeColor::named("panel"));
        t.table.body.all.background = Element::Blank;
        t.table.row_group.background = Element::Blank;
        t.table.heading.spanner.background = Element::Blank;
        t
    }

    /// White panel, no grid, black axis baselines and ticks, and a
    /// grey85 strip with a 1pt border. Mirrors ggplot2's
    /// `theme_classic()`.
    pub fn classic() -> Self {
        let mut t = Theme::bw();
        t.plot.panel_border = Element::Blank;
        t.plot.panel_grid_major = PerChannel {
            all: Element::Blank,
            by_channel: [Element::Inherit, Element::Inherit],
        };
        t.plot.panel_grid_minor = PerChannel {
            all: Element::Blank,
            by_channel: [Element::Inherit, Element::Inherit],
        };
        t.plot.axis.all.line = Element::Set(LineElement {
            color: Some(ThemeColor::Ink),
            linewidth_pt: Some(Length::Abs(0.5)),
            ..LineElement::default()
        });
        // Classic's ticks are plain `element_line()`: ink, not grey20.
        for ticks in [&mut t.plot.axis.all.ticks, &mut t.plot.axis.all.ticks_minor] {
            if let Element::Set(line) = ticks {
                line.color = Some(ThemeColor::Ink);
            }
        }
        // The strip border doubles to rel(2) — 1pt at the base size.
        if let Element::Set(rect) = &mut t.plot.strip_background.all {
            rect.linewidth_pt = Some(Length::Abs(1.0));
        }
        // Classic's table is the gt look — ruled, unfilled — with
        // the typography unpinned: every text slot and cell inherits
        // the theme's shared elements rather than gt's own sizes,
        // #333 and centered alignment, so the table's text reads
        // exactly like the plot's. One addition over gt: the body
        // box closes with a light 1.5pt rule along its top and
        // bottom edges.
        t.table = gt_inheriting_text();
        let light = ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, 44.0 / 255.0);
        t.table.rules.body.frame = Element::Set(RectElement {
            border_widths_pt: Some([
                Some(Length::Abs(1.5)),
                Some(Length::Abs(0.0)),
                Some(Length::Abs(1.5)),
                Some(Length::Abs(0.0)),
            ]),
            border_colors: Some([Some(light.clone()), None, Some(light.clone()), None]),
            ..RectElement::default()
        });
        t
    }

    /// Strip every panel / axis element to `Blank` — only the
    /// data marks render, plus the text that identifies them (titles,
    /// legend). Mirrors ggplot2's `theme_void()`.
    #[allow(clippy::field_reassign_with_default)]
    pub fn void() -> Self {
        let mut t = Theme::default();
        t.background = Element::Blank;
        t.padding = Margin::ZERO;
        // With the padding gone, the title and subtitle take their
        // breathing room as a top margin instead of the default
        // bottom one.
        const HALF_LINE_PT: f64 = super::element::DEFAULT_TEXT_SIZE_PT / 2.0;
        if let Element::Set(title) = &mut t.title {
            title.margin = Some(Margin::new(
                Length::Abs(HALF_LINE_PT),
                Length::Abs(0.0),
                Length::Abs(0.0),
                Length::Abs(0.0),
            ));
        }
        if let Element::Set(subtitle) = &mut t.subtitle {
            subtitle.margin = Some(Margin::new(
                Length::Abs(HALF_LINE_PT),
                Length::Abs(0.0),
                Length::Abs(0.0),
                Length::Abs(0.0),
            ));
        }
        t.plot.panel_background = Element::Blank;
        t.plot.panel_border = Element::Blank;
        t.plot.panel_grid_major = PerChannel {
            all: Element::Blank,
            by_channel: [Element::Inherit, Element::Inherit],
        };
        t.plot.panel_grid_minor = PerChannel {
            all: Element::Blank,
            by_channel: [Element::Inherit, Element::Inherit],
        };
        t.plot.strip_background.all = Element::Blank;
        t.plot.axis = super::axis::PerAxis::new(super::axis::AxisTheme {
            title: Element::Blank,
            text: Element::Blank,
            line: Element::Blank,
            ticks: Element::Blank,
            ticks_minor: Element::Blank,
            ..super::axis::AxisTheme::default()
        });
        // Keys keep their glyphs but lose the grey92 swatch frame.
        t.plot.legend.key.frame = Element::Blank;
        // A table's rules and fills are chrome like the grid and
        // axis lines; the cell text is the data. Reset the rules to
        // a default `TableRules` — all `Inherit`, which resolves to
        // no rule drawn — and blank every cell fill and underline.
        t.table.rules = super::table::TableRules::default();
        t.table.body.all.background = Element::Blank;
        t.table.summary.background = Element::Blank;
        t.table.row_group.background = Element::Blank;
        t.table.heading.spanner.background = Element::Blank;
        t
    }

    /// Replace the palette wholesale. Element references re-resolve
    /// at next render. Sugar for `.with_palette(Palette::new(paper,
    /// ink, accent))`.
    pub fn with_palette_anchors(self, paper: Color, ink: Color, accent: Color) -> Self {
        self.with_palette(Palette::new(paper, ink, accent))
    }
}

/// The gt table with its typography unpinned: the four free-text
/// slots fall back to the theme's shared title / subtitle / caption
/// and root text, and every cell-text color pin (gt's #333) is
/// dropped so the root text's color flows through. Structural
/// styling — gt's rules, paddings and alignment — is untouched,
/// except that the body, row-group and summary cells take the default
/// table's rel(0.8) text size, so the table's rows space exactly as
/// the other built-in themes' do.
fn gt_inheriting_text() -> super::table::TableTheme {
    let mut table = super::table::TableTheme::gt();
    table.title = Element::Inherit;
    table.subtitle = Element::Inherit;
    table.caption = Element::Inherit;
    table.footnote = Element::Inherit;
    for cell in [
        &mut table.heading.all,
        &mut table.heading.spanner,
        &mut table.heading.column_label,
        &mut table.heading.stub_head,
        &mut table.body.all,
        &mut table.row_group,
        &mut table.summary,
    ] {
        if let Element::Set(text) = &mut cell.text {
            text.color = None;
        }
    }
    for cell in [
        &mut table.body.all,
        &mut table.row_group,
        &mut table.summary,
    ] {
        if let Element::Set(text) = &mut cell.text {
            text.size_pt = Some(Length::Rel(0.8));
        }
    }
    table
}

/// Repoint every table rule that follows the palette's `grid` level
/// at a different color. Variants whose grid lines are not the
/// default level call this so the table's rules keep matching the
/// plot's grid; strip-colored elements (the spanner underline, the
/// row-group fill, the grand-summary box) are untouched.
fn recolor_grid_rules(table: &mut super::table::TableTheme, color: ThemeColor) {
    let line = |l: &mut Element<LineElement>| {
        if let Element::Set(l) = l {
            l.color = Some(color.clone());
        }
    };
    line(&mut table.rules.body.horizontal);
    line(&mut table.rules.stub.vertical);
    line(&mut table.rules.row_group.horizontal);
    for frame in [
        &mut table.rules.body.frame,
        &mut table.rules.stub.frame,
        &mut table.rules.summary.frame,
    ] {
        if let Element::Set(rect) = frame {
            rect.color = Some(color.clone());
            if let Some(colors) = &mut rect.border_colors {
                for c in colors.iter_mut() {
                    if c.is_some() {
                        *c = Some(color.clone());
                    }
                }
            }
        }
    }
}

/// Scale every rule width a table draws — interior lines, region
/// frames, the spanner underline — by `factor`. `Length::Rel` widths
/// are left alone.
fn scale_rule_widths(table: &mut super::table::TableTheme, factor: f64) {
    fn scale(w: &mut Length, factor: f64) {
        if let Length::Abs(pt) = w {
            *pt *= factor;
        }
    }
    fn scale_rect(r: &mut RectElement, factor: f64) {
        if let Some(w) = &mut r.linewidth_pt {
            scale(w, factor);
        }
        if let Some(widths) = &mut r.border_widths_pt {
            for w in widths.iter_mut().flatten() {
                scale(w, factor);
            }
        }
    }
    for line in [
        &mut table.rules.body.horizontal,
        &mut table.rules.stub.vertical,
        &mut table.rules.row_group.horizontal,
    ] {
        if let Element::Set(line) = line {
            if let Some(w) = &mut line.linewidth_pt {
                scale(w, factor);
            }
        }
    }
    for frame in [
        &mut table.rules.body.frame,
        &mut table.rules.stub.frame,
        &mut table.rules.summary.frame,
        &mut table.rules.grand_summary.frame,
        &mut table.heading.spanner.background,
    ] {
        if let Element::Set(rect) = frame {
            scale_rect(rect, factor);
        }
    }
}
