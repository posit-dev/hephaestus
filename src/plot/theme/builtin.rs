//! Pre-built themes — `Theme::default()` / `dark()` / `minimal()` /
//! `classic()` / `bw()` / `void()`.
//!
//! Every variant starts from `Theme::default()` (ggplot2's
//! `theme_grey`) and restates the matching ggplot2 theme's element
//! overrides: ggplot2's `col_mix(ink, paper, x)` becomes
//! `mix(Paper, Ink, 1 - x)` and its `base_line_size` is 11/22 =
//! 0.5pt. The default theme's table matches its panel look
//! (`TableTheme::gray()`); the other variants keep the gt table
//! (`TableTheme::gt()`), whose text and rules are palette-relative
//! mixes against the same black-ink / white-paper palette every
//! ggplot2 theme shares.

use super::cascade::{PerChannel, Sided};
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
        t.plot.panel_background = Element::Set(RectElement {
            fill: Some(ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, 0.501)),
            color: None,
            linewidth_pt: Some(Length::Abs(0.0)),
            ..RectElement::default()
        });
        let grid = |pt: f64| LineElement {
            color: Some(ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, 0.58)),
            linewidth_pt: Some(Length::Abs(pt)),
            ..LineElement::default()
        };
        t.plot.panel_grid_major = PerChannel::new(grid(0.25));
        t.plot.panel_grid_minor = PerChannel::new(grid(0.125));
        // Ticks match the grid's half width; the grey20 color is the
        // one the default already uses.
        for ticks in [&mut t.plot.axis.all.ticks, &mut t.plot.axis.all.ticks_minor] {
            if let Element::Set(line) = ticks {
                line.linewidth_pt = Some(Length::Abs(0.25));
            }
        }
        t.plot.strip_background = Sided::new(RectElement {
            fill: Some(ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, 0.85)),
            color: None,
            linewidth_pt: Some(Length::Abs(0.0)),
            ..RectElement::default()
        });
        if let Element::Set(text) = &mut t.plot.strip_text.all {
            text.color = Some(ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, 0.101));
        }
        // Keys lose the grey92 swatch: outside theme_grey ggplot2's
        // legend key is paper-filled.
        if let Element::Set(frame) = &mut t.plot.legend.key.frame {
            frame.fill = Some(ThemeColor::Paper);
        }
        // The grey table belongs to the default theme alone.
        t.table = super::table::TableTheme::gt();
        t
    }

    /// White panel with a grey20 border, grey92 grid lines, and a
    /// bordered grey85 strip. Mirrors ggplot2's `theme_bw()`.
    #[allow(clippy::field_reassign_with_default)]
    pub fn bw() -> Self {
        let mut t = Theme::default();
        let grey20 = || ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, 0.8);
        let grey92 = || ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, 0.08);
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
        // The grey table belongs to the default theme alone.
        t.table = super::table::TableTheme::gt();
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
        // A table's rules are chrome like the grid and axis lines;
        // the cell text is the data. Start from the gt table — the
        // grey table belongs to the default theme alone — and reset
        // its rules to a default `TableRules`, which is all `Inherit`
        // and resolves to no rule drawn. The spanner and row-group
        // underlines are cell borders rather than region rules, so
        // they are blanked separately.
        t.table = super::table::TableTheme::gt();
        t.table.rules = super::table::TableRules::default();
        t.table.heading.spanner.background = Element::Blank;
        t.table.row_group.background = Element::Blank;
        t
    }

    /// Replace the palette wholesale. Element references re-resolve
    /// at next render. Sugar for `.with_palette(Palette::new(paper,
    /// ink, accent))`.
    pub fn with_palette_anchors(self, paper: Color, ink: Color, accent: Color) -> Self {
        self.with_palette(Palette::new(paper, ink, accent))
    }
}
