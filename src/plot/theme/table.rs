//! Table theming — a structural cascade in the spirit of the axis one.
//!
//! A table is a small set of structural roles — a heading block
//! (spanner rows, the column-label row, the stub head), body rows, a
//! stub column, and the rules between them — and each role is a sparse
//! sub-theme that cascades from a shared layer down to a specific one,
//! per field. This mirrors how [`PerAxis`](super::PerAxis) layers
//! `by_channel_side` over `by_channel` over `all` rather than giving
//! every chrome slot its own flat field.
//!
//! The cascade for a body cell walks: row parity → column parity →
//! `body.all` (both parities via [`Alternating`]) → the theme's root
//! elements → concrete defaults. A stub cell inserts the `stub` layer
//! above its row's parity, so stub text inherits the row's striping
//! unless the stub overrides it. Heading kinds resolve `spanner` /
//! `column_label` / `stub_head` over `heading.all`; row-group labels
//! and summary cells resolve their layers over `body.all`. A cell's
//! own aesthetics (`TableCell::aesthetics`) sit above all of it.
//! [`TableTheme::resolved_cell`] is the one entry point.

use super::cascade::Alternating;
use super::element::{
    line_concrete_defaults, text_concrete_defaults, Element, LineElement, RectElement, TextElement,
};
use super::font::{FontSpec, FontWeight};
use super::length::{Length, Margin, MarginPart};
use super::palette::ThemeColor;
use crate::plot::table::TableCellKind;

/// Sparse cell theme — the text, background and padding of one
/// structural layer of cells: a heading kind, a body-row or
/// body-column parity, the stub, row-group labels, summaries, or one
/// cell's own aesthetics. Every field falls through when `Inherit`,
/// exactly as on [`super::AxisTheme`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TableCellTheme {
    /// Cell text.
    pub text: Element<TextElement>,
    /// Cell background fill and borders. A border is not stroked
    /// around the cell's rect: each side claims the grid edge it lies
    /// on, competing with the neighboring cell's side and with any
    /// [`TableRules`] line on that edge. The wider claim wins; ties
    /// break toward a cell border over any rule, then a cell in the
    /// `labels` region (spanners, column labels, stub head) over any
    /// other cell, then the top/left cell over the bottom/right one.
    pub background: Element<RectElement>,
    /// Cell padding. Sparse per side: an unset side — and a `None`
    /// field — resolves to [`TableTheme::cell_padding`]'s side.
    pub padding: Option<MarginPart>,
}

/// The heading block cascade — `all` styles every heading cell, the
/// kind layers override it per cell kind.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TableHeading {
    /// Applies to every heading cell.
    pub all: TableCellTheme,
    /// Spanners — labels spanning several columns.
    pub spanner: TableCellTheme,
    /// Column labels.
    pub column_label: TableCellTheme,
    /// The corner cell above the stub column.
    pub stub_head: TableCellTheme,
}

/// One structural region's rules: the separators between its own rows
/// and columns, and the frame around it. Every field falls through
/// when `Inherit`, exactly as on [`TableCellTheme`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RegionRules {
    /// Interior row separators.
    pub horizontal: Element<LineElement>,
    /// Interior column separators.
    pub vertical: Element<LineElement>,
    /// The region's frame, drawn per border side. `fill` and
    /// `corner_radius` are unused by rules.
    pub frame: Element<RectElement>,
}

/// The region table: every rule-bearing region, declared once with
/// its cascade parent, tie rank and frame behavior. The macro expands
/// the declaration into [`RuleRegion`], [`TableRules`],
/// [`TableRules::region`] and the region's metadata methods, so the
/// enum, the struct, the accessor and the cascade machinery can never
/// drift apart — a region exists exactly where this table lists it.
///
/// - `parent` — the region the interiors and frame cascade through
///   before reaching `all` (the root, with no parent). `stub`,
///   `summary` and `row_group` are the body's children, so a body
///   frame side (e.g. the table's bottom rule) runs under the stub
///   column and the summary rows without being set there too;
///   `grand_summary` cascades through `summary`.
/// - `rank` — the tie-break when two claims on an edge segment
///   compete at equal width: lower wins, so the more specific region
///   keeps its rule. The grand summary outranks the summary on every
///   account. Frame paint order derives from the same rank — regions
///   paint in ascending rank, cell borders last — so there is one
///   ordering, not two. Ranks must be at least 3: the edge walk ranks
///   cell-border claims 0–2 in the same space, which is what makes
///   a cell border beat every region rule at equal width. A const
///   assertion below the table enforces it.
/// - `frame_within_body` — the region's frame claims only edges
///   internal to the body box: facing any region within the body its
///   frame claims; facing the body's outer border the claim delegates
///   to the body's frame, so the box closes with the body's own
///   border.
macro_rules! rule_regions {
    ($(
        $(#[$doc:meta])*
        $variant:ident, $field:ident,
        parent: $parent:expr, rank: $rank:expr, frame_within_body: $fwb:expr;
    )+) => {
        /// A rule-bearing region of a table, for [`TableRules::region`].
        /// Generated by the region table — see it for the cascade
        /// parents, tie ranks and frame behavior of each region.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum RuleRegion {
            $(
                $(#[$doc])*
                $variant,
            )+
        }

        /// Rules — the lines separating a table's regions, one
        /// [`RegionRules`] per region. Each region owns its interior
        /// separators and a per-side frame, claimed by cell adjacency
        /// rather than by assumed block layout: a region's frame side
        /// claims every edge segment where the region meets a
        /// different region, a void, or the table edge, so
        /// interleaved blocks box themselves without special cases.
        /// Where two regions meet, both facing sides compete per
        /// segment — the wider claim wins, ties break by
        /// [`RuleRegion::rank`]: cell border > `row_group` > `labels`
        /// > `header` > `stub` > `body` > `grand_summary` > `summary`
        /// > `footer` > `all`.
        #[derive(Debug, Clone, Default, PartialEq)]
        pub struct TableRules {
            $(
                $(#[$doc])*
                pub $field: RegionRules,
            )+
        }

        // Cell-border claims take tie ranks 0–2 on the same scale;
        // a region ranked among them would tie with a cell border
        // instead of losing to it.
        const _: () = {
            $(assert!($rank >= 3, "region tie ranks start at 3");)+
        };

        impl RuleRegion {
            /// The number of regions, for tables indexed by
            /// `region as usize`.
            pub(crate) const COUNT: usize = [$(RuleRegion::$variant),+].len();

            /// The region's cascade parent — the region its interiors
            /// and frame fall through to next, ending at `All`.
            pub fn parent(self) -> Option<RuleRegion> {
                match self {
                    $(RuleRegion::$variant => $parent,)+
                }
            }

            /// The region's tie rank on a competing claim — lower
            /// wins. Frame paint order is ascending rank, so the more
            /// specific region's frame draws first and the table box
            /// last. Always at least 3: ranks 0–2 belong to cell-border
            /// claims, which beat every region at equal width.
            pub fn rank(self) -> u8 {
                match self {
                    $(RuleRegion::$variant => $rank,)+
                }
            }

            /// True when the region's frame claims only edges internal
            /// to the body box, delegating to the body's frame at the
            /// body's outer border.
            pub(crate) fn frame_within_body(self) -> bool {
                match self {
                    $(RuleRegion::$variant => $fwb,)+
                }
            }

            /// The region and its ancestors, most specific first,
            /// ending at `All`.
            pub(crate) fn lineage(self) -> impl Iterator<Item = RuleRegion> {
                std::iter::successors(Some(self), |r| r.parent())
            }

            /// True when the body is the region itself or one of its
            /// ancestors.
            pub(crate) fn is_within_body(self) -> bool {
                self.lineage().any(|r| r == RuleRegion::Body)
            }
        }

        impl TableRules {
            /// The rules of one region.
            pub fn region(&self, region: RuleRegion) -> &RegionRules {
                match region {
                    $(RuleRegion::$variant => &self.$field,)+
                }
            }
        }
    };
}

rule_regions! {
    /// The whole-table region. Its `frame` is the box around every
    /// cell — title and caption included — and the cascade parent of
    /// every region frame; its interiors never claim and serve only
    /// as the shared fallback the region interiors cascade over.
    All, all, parent: None, rank: 11, frame_within_body: false;
    /// Title and subtitle.
    Header, header, parent: Some(RuleRegion::All), rank: 5, frame_within_body: false;
    /// The column-label block: spanners, column labels, the stub head.
    Labels, labels, parent: Some(RuleRegion::All), rank: 4, frame_within_body: false;
    /// The stub column; the body's child, so a body frame side runs
    /// under the stub column without being set there too.
    Stub, stub, parent: Some(RuleRegion::Body), rank: 6, frame_within_body: false;
    /// Body rows: data cells and row-group labels.
    Body, body, parent: Some(RuleRegion::All), rank: 7, frame_within_body: false;
    /// Summary rows; the body's child. Only the frame's top and bottom
    /// claim by default: a summary/summary edge is a same-region
    /// interior (zeroed — gt draws no rule between summary rows), so
    /// the rules box each contiguous run of summary rows rather than
    /// every row.
    Summary, summary, parent: Some(RuleRegion::Body), rank: 9, frame_within_body: true;
    /// Grand summary rows; cascades through `summary`, so the summary
    /// frame carries over unless overridden — the default replaces it
    /// with a double rule at each end of the run, gt's grand-summary
    /// mark. Outranks the summary: where a summary run meets a grand
    /// summary run the edge belongs to the grand summary.
    GrandSummary, grand_summary, parent: Some(RuleRegion::Summary), rank: 8, frame_within_body: true;
    /// Footnotes and the caption (gt's `<tfoot>`): outside the body
    /// box, so the body's bottom rule closes above them.
    Footer, footer, parent: Some(RuleRegion::All), rank: 10, frame_within_body: false;
    /// The row-group separator. An edge-only region: no cell kind maps
    /// to it — group membership is structural (a `group` tag on
    /// [`Table::row_group`], orthogonal to a row's region), and the
    /// region's `horizontal` claims every boundary where two different
    /// groups meet — a group against ungrouped rows carries no
    /// row-group rule — across the full gridded width, so it spills
    /// over the stub column with no separate stub setting, and fires
    /// identically whether the group is labelled by a full-width
    /// [`TableCellKind::RowGroup`] cell or a stub-placed one. The
    /// `vertical` and `frame` slots never claim; the label cells stay
    /// in the body and stub regions, so the body box encloses the
    /// bands. Cascades through `body`, so a body-wide rule recolor
    /// reaches the separator unless it sets a color of its own.
    ///
    /// [`Table::row_group`]: crate::plot::Table::row_group
    /// [`TableCellKind::RowGroup`]: crate::plot::TableCellKind::RowGroup
    RowGroup, row_group, parent: Some(RuleRegion::Body), rank: 3, frame_within_body: false;
}

/// A side of a region's frame, indexing the `[top, right, bottom,
/// left]` order of [`RectElement::side_widths_pt`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameSide {
    /// The region's top edge.
    Top,
    /// The region's right edge.
    Right,
    /// The region's bottom edge.
    Bottom,
    /// The region's left edge.
    Left,
}

impl FrameSide {
    /// The side's index into `[top, right, bottom, left]` arrays.
    pub(crate) fn index(self) -> usize {
        match self {
            FrameSide::Top => 0,
            FrameSide::Right => 1,
            FrameSide::Bottom => 2,
            FrameSide::Left => 3,
        }
    }
}

/// Interior separator orientation, for [`RulePosition::Interior`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InteriorOrientation {
    /// Between the region's own rows.
    Horizontal,
    /// Between the region's own columns.
    Vertical,
}

/// Which rule to resolve, for [`TableTheme::resolved_rule`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RulePosition {
    /// A side of a region's frame.
    Frame(RuleRegion, FrameSide),
    /// A region's interior separators.
    Interior(RuleRegion, InteriorOrientation),
}

/// A fully cascaded rule — color, width and dash, ready to stroke.
/// `Length` stays unresolved so the draw path resolves against the
/// same default parent as other chrome lines.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedRule {
    /// Stroke color.
    pub color: ThemeColor,
    /// Stroke width in pt.
    pub linewidth_pt: Length,
    /// Dash pattern; `None` or empty for a solid rule.
    pub linetype: Option<std::sync::Arc<[crate::scales::value::LinetypeStep]>>,
    /// Single or double stroke.
    pub style: super::element::LineStyle,
}

/// A fully cascaded cell-region style — the table renderer reads
/// this directly, so no theme walking lives in the draw path.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedTableCells {
    /// Cascaded text style. `Length::Rel` fields stay unresolved; the
    /// renderer applies them against the same per-call parents as
    /// other chrome text. `None` when any layer said `Blank` — the
    /// cell's text is not drawn.
    pub text: Option<TextElement>,
    /// Cascaded background. `None` when any layer said `Blank` or no
    /// layer set a fill — nothing is drawn.
    pub background: Option<RectElement>,
    /// Cascaded padding. Sparse per side; unset sides resolve to
    /// [`TableTheme::cell_padding`].
    pub padding: Option<MarginPart>,
}

impl ResolvedTableCells {
    /// Merge a cell's own aesthetics over its resolved style, per
    /// field. `Inherit` leaves the resolved value untouched; `Blank`
    /// hides (no text, or no fill); `Set` merges per field. This is
    /// the outermost layer of the cascade, above every structural
    /// layer.
    pub(crate) fn with_override(self, o: &TableCellTheme) -> ResolvedTableCells {
        let text = match (&o.text, self.text) {
            (Element::Blank, _) => None,
            (Element::Set(v), base) => {
                let base = base.unwrap_or_else(crate::plot::theme::text_concrete_defaults);
                Some(v.cascade(&base))
            }
            (Element::Inherit, base) => base,
        };
        let background = match (&o.background, self.background) {
            (Element::Blank, _) => None,
            (Element::Set(v), base) => {
                // An empty base, not the concrete defaults: the
                // override sets exactly what it names, and the
                // defaults' 1pt border would otherwise conjure a
                // border on every side the override left alone.
                let base = base.unwrap_or_default();
                Some(v.cascade(&base))
            }
            (Element::Inherit, base) => base,
        };
        ResolvedTableCells {
            text,
            background,
            padding: match (&o.padding, &self.padding) {
                (Some(s), Some(p)) => Some(s.cascade(p)),
                (Some(s), None) => Some(*s),
                (None, p) => *p,
            },
        }
    }
}

/// Theme for a complete table — heading block, body rows, stub
/// column, row groups, summary rows, rules, and the table's own
/// title / subtitle / caption / footnotes.
#[derive(Debug, Clone, PartialEq)]
pub struct TableTheme {
    /// Text of [`TableCellKind::Title`] cells.
    ///
    /// [`TableCellKind::Title`]: crate::plot::TableCellKind::Title
    pub title: Element<TextElement>,
    /// Text of [`TableCellKind::Subtitle`] cells.
    ///
    /// [`TableCellKind::Subtitle`]: crate::plot::TableCellKind::Subtitle
    pub subtitle: Element<TextElement>,
    /// Text of [`TableCellKind::Caption`] cells.
    ///
    /// [`TableCellKind::Caption`]: crate::plot::TableCellKind::Caption
    pub caption: Element<TextElement>,
    /// Text of [`TableCellKind::Footnote`] cells.
    ///
    /// [`TableCellKind::Footnote`]: crate::plot::TableCellKind::Footnote
    pub footnote: Element<TextElement>,
    /// Heading-block cascade: `all` → spanner / column-label /
    /// stub-head.
    pub heading: TableHeading,
    /// Body-row cascade with odd/even parity layers. Striping is
    /// `body.even.background = Set(..)`; nothing else changes.
    pub body: Alternating<TableCellTheme>,
    /// Body-column cascade, the second parity axis. A body cell
    /// resolves its row parity above its column parity above
    /// `body.all`, so column striping shows through wherever the row
    /// layers set nothing. Parity counts from the first non-stub
    /// column, the way row parity counts from the first body row:
    /// stub columns never take a column layer and don't shift the
    /// parity of the body columns after them.
    pub columns: Alternating<TableCellTheme>,
    /// Stub-column cells, resolved above the cell's body-row parity
    /// layer so a stub inherits its row's striping unless it sets a
    /// background of its own.
    pub stub: TableCellTheme,
    /// Row-group labels, full-width and stub-placed alike, resolved
    /// over `body.all` — group labels read as part of the body unless
    /// styled otherwise.
    pub row_group: TableCellTheme,
    /// Summary cells, resolved over `body.all` for the same reason.
    /// The rules separating a summary run from the body live in
    /// [`TableRules::summary`], not here — a cell border would draw
    /// between consecutive summary rows too.
    pub summary: TableCellTheme,
    /// Grand summary cells, resolved over `summary` — the summary look
    /// unless styled otherwise.
    pub grand_summary: TableCellTheme,
    /// The rules between regions.
    pub rules: TableRules,
    /// Inner padding of every cell. The role layers override it per
    /// kind through [`TableCellTheme::padding`]; the four free-text
    /// slots, which are not cell themes, take their own fields below.
    pub cell_padding: Margin,
    /// Inner padding of the title cell.
    pub title_padding: Margin,
    /// Inner padding of the subtitle cell.
    pub subtitle_padding: Margin,
    /// Inner padding of the caption cell.
    pub caption_padding: Margin,
    /// Inner padding of a footnote cell.
    pub footnote_padding: Margin,
    /// Horizontal anchoring of the whole table within its panel when
    /// the panel is wider than the table. With `Auto` composition
    /// tracks the panel is the table's size and this has no effect.
    pub halign: super::element::HAlign,
    /// Vertical anchoring of the whole table within its panel when the
    /// panel is taller than the table. With `Auto` composition tracks
    /// the panel is the table's size and this has no effect.
    pub valign: super::element::VAlign,
    /// Horizontal gap between adjacent spanners, split evenly between
    /// the two sides: a spanner's background fill and border claims
    /// are inset from its track edges by half this amount, so the
    /// fills and rules of two neighboring spanners never touch — the
    /// trimmed look of a booktabs `\cmidrule`. Cell text stays
    /// centered on the full tracks. Zero leaves a spanner flush with
    /// its tracks; the default theme trims 6pt.
    pub spanner_gap: Length,
}

impl TableTheme {
    /// The null table theme: every cell layer and rule `Inherit`,
    /// paddings and the spanner gap zeroed. Cells render their text
    /// alone — no fills, no rules — resolved through the root
    /// elements and the concrete defaults. The table half of
    /// [`Theme::null`](super::theme::Theme::null).
    pub fn null() -> Self {
        Self {
            title: Element::Inherit,
            subtitle: Element::Inherit,
            caption: Element::Inherit,
            footnote: Element::Inherit,
            heading: TableHeading::default(),
            body: Alternating::default(),
            columns: Alternating::default(),
            stub: TableCellTheme::default(),
            row_group: TableCellTheme::default(),
            summary: TableCellTheme::default(),
            grand_summary: TableCellTheme::default(),
            rules: TableRules::default(),
            cell_padding: Margin::ZERO,
            title_padding: Margin::ZERO,
            subtitle_padding: Margin::ZERO,
            caption_padding: Margin::ZERO,
            footnote_padding: Margin::ZERO,
            halign: super::element::HAlign::default(),
            valign: super::element::VAlign::default(),
            spanner_gap: Length::Abs(0.0),
        }
    }
}

/// Sparse mirror of [`TableCellTheme`], carried by theme parts.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TableCellThemePart {
    /// Optional cell-text override.
    pub text: Option<Element<super::element::TextElementPart>>,
    /// Optional cell-background override.
    pub background: Option<Element<super::element::RectElementPart>>,
    /// Cell padding: `None` keeps the base, `Some(None)` clears the
    /// cell's own override (the shared `cell_padding` reads through),
    /// `Some(Some(_))` sets — merged per side.
    pub padding: Option<Option<MarginPart>>,
}

impl TableCellThemePart {
    /// True when the part states nothing.
    pub fn is_empty(&self) -> bool {
        self == &TableCellThemePart::default()
    }

    /// Apply this override in place onto `cell`.
    pub fn apply_to(&self, cell: &mut TableCellTheme) {
        if let Some(ref part) = self.text {
            super::element::apply_slot(&mut cell.text, part);
        }
        if let Some(ref part) = self.background {
            super::element::apply_slot(&mut cell.background, part);
        }
        if let Some(ref padding) = self.padding {
            cell.padding = match padding {
                None => None,
                Some(part) => Some(match cell.padding {
                    Some(ref existing) => part.cascade(existing),
                    None => *part,
                }),
            };
        }
    }

    /// The part that means "`self` layered over `base`".
    pub fn merged_over(&self, base: &Self) -> Self {
        Self {
            text: super::element::compose_opt_slot(&self.text, &base.text),
            background: super::element::compose_opt_slot(&self.background, &base.background),
            padding: match (&self.padding, &base.padding) {
                (None, b) => *b,
                (Some(None), _) => Some(None),
                (Some(Some(o)), Some(Some(b))) => Some(Some(o.cascade(b))),
                (Some(o), _) => o.map(Some),
            },
        }
    }
}

/// Sparse mirror of [`TableHeading`], layer by layer.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TableHeadingPart {
    /// Optional heading-wide override.
    pub all: Option<TableCellThemePart>,
    /// Optional spanner-cell override.
    pub spanner: Option<TableCellThemePart>,
    /// Optional column-label override.
    pub column_label: Option<TableCellThemePart>,
    /// Optional stub-head override.
    pub stub_head: Option<TableCellThemePart>,
}

impl TableHeadingPart {
    /// True when the part states nothing.
    pub fn is_empty(&self) -> bool {
        self == &TableHeadingPart::default()
    }

    /// Apply this override in place onto `heading`, layer by layer.
    pub fn apply_to(&self, heading: &mut TableHeading) {
        if let Some(ref part) = self.all {
            part.apply_to(&mut heading.all);
        }
        if let Some(ref part) = self.spanner {
            part.apply_to(&mut heading.spanner);
        }
        if let Some(ref part) = self.column_label {
            part.apply_to(&mut heading.column_label);
        }
        if let Some(ref part) = self.stub_head {
            part.apply_to(&mut heading.stub_head);
        }
    }

    /// The part that means "`self` layered over `base`".
    pub fn merged_over(&self, base: &Self) -> Self {
        fn m(
            own: &Option<TableCellThemePart>,
            base: &Option<TableCellThemePart>,
        ) -> Option<TableCellThemePart> {
            match (own, base) {
                (None, b) => b.clone(),
                (Some(o), Some(b)) => Some(o.merged_over(b)),
                (Some(o), None) => Some(o.clone()),
            }
        }
        Self {
            all: m(&self.all, &base.all),
            spanner: m(&self.spanner, &base.spanner),
            column_label: m(&self.column_label, &base.column_label),
            stub_head: m(&self.stub_head, &base.stub_head),
        }
    }
}

/// Sparse mirror of [`RegionRules`], slot by slot.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RegionRulesPart {
    /// Optional horizontal-interior override.
    pub horizontal: Option<Element<super::element::LineElementPart>>,
    /// Optional vertical-interior override.
    pub vertical: Option<Element<super::element::LineElementPart>>,
    /// Optional frame override.
    pub frame: Option<Element<super::element::RectElementPart>>,
}

impl RegionRulesPart {
    /// True when the part states nothing.
    pub fn is_empty(&self) -> bool {
        self == &RegionRulesPart::default()
    }

    /// Apply this override in place onto `rules`.
    pub fn apply_to(&self, rules: &mut RegionRules) {
        if let Some(ref part) = self.horizontal {
            super::element::apply_slot(&mut rules.horizontal, part);
        }
        if let Some(ref part) = self.vertical {
            super::element::apply_slot(&mut rules.vertical, part);
        }
        if let Some(ref part) = self.frame {
            super::element::apply_slot(&mut rules.frame, part);
        }
    }

    /// The part that means "`self` layered over `base`".
    pub fn merged_over(&self, base: &Self) -> Self {
        Self {
            horizontal: super::element::compose_opt_slot(&self.horizontal, &base.horizontal),
            vertical: super::element::compose_opt_slot(&self.vertical, &base.vertical),
            frame: super::element::compose_opt_slot(&self.frame, &base.frame),
        }
    }
}

/// Sparse mirror of [`TableRules`], region by region.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TableRulesPart {
    /// Optional whole-table-region override.
    pub all: Option<RegionRulesPart>,
    /// Optional header-region override.
    pub header: Option<RegionRulesPart>,
    /// Optional labels-region override.
    pub labels: Option<RegionRulesPart>,
    /// Optional stub-region override.
    pub stub: Option<RegionRulesPart>,
    /// Optional body-region override.
    pub body: Option<RegionRulesPart>,
    /// Optional summary-region override.
    pub summary: Option<RegionRulesPart>,
    /// Optional grand-summary-region override.
    pub grand_summary: Option<RegionRulesPart>,
    /// Optional footer-region override.
    pub footer: Option<RegionRulesPart>,
    /// Optional row-group-region override.
    pub row_group: Option<RegionRulesPart>,
}

impl TableRulesPart {
    /// True when the part states nothing.
    pub fn is_empty(&self) -> bool {
        self == &TableRulesPart::default()
    }

    /// Apply this override in place onto `rules`, region by region.
    pub fn apply_to(&self, rules: &mut TableRules) {
        macro_rules! region {
            ($name:ident) => {
                if let Some(ref part) = self.$name {
                    part.apply_to(&mut rules.$name);
                }
            };
        }
        region!(all);
        region!(header);
        region!(labels);
        region!(stub);
        region!(body);
        region!(summary);
        region!(grand_summary);
        region!(footer);
        region!(row_group);
    }

    /// The part that means "`self` layered over `base`".
    pub fn merged_over(&self, base: &Self) -> Self {
        fn m(
            own: &Option<RegionRulesPart>,
            base: &Option<RegionRulesPart>,
        ) -> Option<RegionRulesPart> {
            match (own, base) {
                (None, b) => b.clone(),
                (Some(o), Some(b)) => Some(o.merged_over(b)),
                (Some(o), None) => Some(o.clone()),
            }
        }
        Self {
            all: m(&self.all, &base.all),
            header: m(&self.header, &base.header),
            labels: m(&self.labels, &base.labels),
            stub: super::element::merge_part(&self.stub, &base.stub),
            body: m(&self.body, &base.body),
            summary: super::element::merge_part(&self.summary, &base.summary),
            grand_summary: super::element::merge_part(&self.grand_summary, &base.grand_summary),
            footer: m(&self.footer, &base.footer),
            row_group: super::element::merge_part(&self.row_group, &base.row_group),
        }
    }
}

/// Sparse mirror of [`TableTheme`] — every field is optional. Applied
/// through [`ThemePart`](super::theme::ThemePart) for per-`Table`
/// overrides merged on top of the composition's theme at render time,
/// field-by-field exactly as [`PlotThemePart`](super::plot::PlotThemePart)
/// does for the plot half.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TableThemePart {
    /// Optional table-title override.
    pub title: Option<Element<super::element::TextElementPart>>,
    /// Optional table-subtitle override.
    pub subtitle: Option<Element<super::element::TextElementPart>>,
    /// Optional table-caption override.
    pub caption: Option<Element<super::element::TextElementPart>>,
    /// Optional footnote override.
    pub footnote: Option<Element<super::element::TextElementPart>>,
    /// Optional heading-cascade override — applied layer by layer.
    pub heading: Option<TableHeadingPart>,
    /// Optional body-row cascade override — applied layer by layer.
    pub body: Option<Alternating<TableCellThemePart>>,
    /// Optional body-column cascade override — applied layer by layer.
    pub columns: Option<Alternating<TableCellThemePart>>,
    /// Optional stub-cell override.
    pub stub: Option<TableCellThemePart>,
    /// Optional row-group override.
    pub row_group: Option<TableCellThemePart>,
    /// Optional summary-row override.
    pub summary: Option<TableCellThemePart>,
    /// Optional grand-summary-row override.
    pub grand_summary: Option<TableCellThemePart>,
    /// Optional rules override — applied region by region.
    pub rules: Option<TableRulesPart>,
    /// Optional default cell-padding override — merged per side.
    pub cell_padding: Option<MarginPart>,
    /// Optional title-cell padding override — merged per side.
    pub title_padding: Option<MarginPart>,
    /// Optional subtitle-cell padding override — merged per side.
    pub subtitle_padding: Option<MarginPart>,
    /// Optional caption-cell padding override — merged per side.
    pub caption_padding: Option<MarginPart>,
    /// Optional footnote-cell padding override — merged per side.
    pub footnote_padding: Option<MarginPart>,
    /// Optional whole-table horizontal anchoring override.
    pub halign: Option<super::element::HAlign>,
    /// Optional whole-table vertical anchoring override.
    pub valign: Option<super::element::VAlign>,
    /// Optional spanner-gap override.
    pub spanner_gap: Option<Length>,
}

impl TableThemePart {
    /// True when the part states nothing.
    pub fn is_empty(&self) -> bool {
        self == &TableThemePart::default()
    }

    /// Apply this override in place onto `table`. Set fields on
    /// `self` win; unset fields leave `table` untouched.
    pub fn apply(&self, table: &mut TableTheme) {
        macro_rules! slot {
            ($name:ident) => {
                if let Some(ref part) = self.$name {
                    super::element::apply_slot(&mut table.$name, part);
                }
            };
        }
        slot!(title);
        slot!(subtitle);
        slot!(caption);
        slot!(footnote);
        if let Some(ref part) = self.heading {
            part.apply_to(&mut table.heading);
        }
        for (part, alternating) in [
            (&self.body, &mut table.body),
            (&self.columns, &mut table.columns),
        ] {
            if let Some(part) = part {
                part.all.apply_to(&mut alternating.all);
                part.odd.apply_to(&mut alternating.odd);
                part.even.apply_to(&mut alternating.even);
            }
        }
        macro_rules! cell {
            ($name:ident) => {
                if let Some(ref part) = self.$name {
                    part.apply_to(&mut table.$name);
                }
            };
        }
        cell!(stub);
        cell!(row_group);
        cell!(summary);
        cell!(grand_summary);
        if let Some(ref part) = self.rules {
            part.apply_to(&mut table.rules);
        }
        macro_rules! merge_padding {
            ($name:ident) => {
                if let Some(ref part) = self.$name {
                    table.$name = part.collapse(table.$name);
                }
            };
        }
        merge_padding!(cell_padding);
        merge_padding!(title_padding);
        merge_padding!(subtitle_padding);
        merge_padding!(caption_padding);
        merge_padding!(footnote_padding);
        if let Some(v) = self.halign {
            table.halign = v;
        }
        if let Some(v) = self.valign {
            table.valign = v;
        }
        if let Some(v) = self.spanner_gap {
            table.spanner_gap = v;
        }
    }

    /// The part that means "`self` layered over `base`".
    pub fn merged_over(&self, base: &Self) -> Self {
        fn alt(
            own: &Option<Alternating<TableCellThemePart>>,
            base: &Option<Alternating<TableCellThemePart>>,
        ) -> Option<Alternating<TableCellThemePart>> {
            match (own, base) {
                (None, b) => b.clone(),
                (Some(o), Some(b)) => Some(Alternating {
                    all: o.all.merged_over(&b.all),
                    odd: o.odd.merged_over(&b.odd),
                    even: o.even.merged_over(&b.even),
                }),
                (Some(o), None) => Some(o.clone()),
            }
        }
        Self {
            title: super::element::compose_opt_slot(&self.title, &base.title),
            subtitle: super::element::compose_opt_slot(&self.subtitle, &base.subtitle),
            caption: super::element::compose_opt_slot(&self.caption, &base.caption),
            footnote: super::element::compose_opt_slot(&self.footnote, &base.footnote),
            heading: super::element::merge_part(&self.heading, &base.heading),
            body: alt(&self.body, &base.body),
            columns: alt(&self.columns, &base.columns),
            stub: super::element::merge_part(&self.stub, &base.stub),
            row_group: super::element::merge_part(&self.row_group, &base.row_group),
            summary: super::element::merge_part(&self.summary, &base.summary),
            grand_summary: super::element::merge_part(&self.grand_summary, &base.grand_summary),
            rules: super::element::merge_part(&self.rules, &base.rules),
            cell_padding: super::element::merge_margin_part(&self.cell_padding, &base.cell_padding),
            title_padding: super::element::merge_margin_part(
                &self.title_padding,
                &base.title_padding,
            ),
            subtitle_padding: super::element::merge_margin_part(
                &self.subtitle_padding,
                &base.subtitle_padding,
            ),
            caption_padding: super::element::merge_margin_part(
                &self.caption_padding,
                &base.caption_padding,
            ),
            footnote_padding: super::element::merge_margin_part(
                &self.footnote_padding,
                &base.footnote_padding,
            ),
            halign: self.halign.or(base.halign),
            valign: self.valign.or(base.valign),
            spanner_gap: self.spanner_gap.or(base.spanner_gap),
        }
    }
}

impl super::element::SparsePart for TableCellThemePart {
    fn merged_over(&self, base: &Self) -> Self {
        TableCellThemePart::merged_over(self, base)
    }
}
impl super::element::SparsePart for TableHeadingPart {
    fn merged_over(&self, base: &Self) -> Self {
        TableHeadingPart::merged_over(self, base)
    }
}
impl super::element::SparsePart for RegionRulesPart {
    fn merged_over(&self, base: &Self) -> Self {
        RegionRulesPart::merged_over(self, base)
    }
}
impl super::element::SparsePart for TableRulesPart {
    fn merged_over(&self, base: &Self) -> Self {
        TableRulesPart::merged_over(self, base)
    }
}

/// gt's heading-block and note-slot padding: 4px vertical / 5px
/// horizontal (px read as pt at 96dpi), tighter than the body's.
fn block_padding() -> Margin {
    Margin::new(
        Length::Abs(3.0),
        Length::Abs(3.75),
        Length::Abs(3.0),
        Length::Abs(3.75),
    )
}

/// gt's body-cell padding: 8px vertical / 5px horizontal.
fn body_padding() -> Margin {
    Margin::new(
        Length::Abs(6.0),
        Length::Abs(3.75),
        Length::Abs(6.0),
        Length::Abs(3.75),
    )
}

/// gt's column-label padding: 5px on every side.
fn label_padding() -> Margin {
    Margin::all(Length::Abs(3.75))
}

impl TableTheme {
    /// The gt look, restated palette-relative so `invert()` carries
    /// it: `#333` text, structural rules in a light grey and the
    /// table's own top and bottom edges in a darker grey — a 2px
    /// rule along both outer edges (the source note sits inside the
    /// frame), under the heading block and the column labels, at each
    /// row-group boundary, boxing each summary run, a double rule
    /// boxing each grand summary run, and a 2px vertical at the
    /// stub's right edge; a 1px rule between body rows. The body
    /// itself carries no frame: the labels' bottom rule closes it
    /// above, and its bottom edge above the footnotes stays open.
    /// Adjacent spanners' rules are trimmed apart by a 6pt gap.
    /// Headings bottom-align onto their separator rules and pad
    /// tighter than the body; title, subtitle and caption are
    /// centered; stub cells right-align against the data they name;
    /// no fills anywhere. The px sizes read as pt at 96dpi (2px =
    /// 1.5pt).
    pub fn gt() -> Self {
        // gt's greys, as paper → ink mixes so a palette swap moves
        // them: #333 text, #d3d3d3 internal rules and the darker
        // #a8a8a8 table box against the default white paper / black
        // ink.
        let ink = || ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, 0.8);
        let light = || ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, 44.0 / 255.0);
        let dark = || ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, 87.0 / 255.0);
        let ink_text = |extra: TextElement| TextElement {
            color: Some(ink()),
            ..extra
        };
        // A region frame claiming only the `on` sides, `[top, right,
        // bottom, left]`: both claims and suppressions are explicit,
        // so an unset side can't inherit the `all` frame's width.
        let frame = |color: ThemeColor, pt: f64, on: [bool; 4]| {
            Element::Set(RectElement {
                color: Some(color),
                linewidth_pt: Some(Length::Abs(pt)),
                border_widths_pt: Some(on.map(|on| Some(Length::Abs(if on { pt } else { 0.0 })))),
                ..RectElement::default()
            })
        };
        // One side of a cell's background border: a bottom rule under
        // the cell, nothing else.
        let bottom_border = |color: ThemeColor, pt: f64| {
            Element::Set(RectElement {
                color: Some(color),
                linewidth_pt: Some(Length::Abs(0.0)),
                border_widths_pt: Some([None, None, Some(Length::Abs(pt)), None]),
                ..RectElement::default()
            })
        };
        let bold = FontSpec {
            weight: Some(FontWeight::BOLD),
            ..FontSpec::default()
        };
        // The text slots cascade through the theme's shared title /
        // subtitle / caption elements: gt pins its own size, color
        // and alignment, regular weight on the title (the shared slot
        // is bold), and zero margins — the table pads its own cells.
        Self {
            title: Element::Set(ink_text(TextElement {
                size_pt: Some(Length::Rel(1.25)),
                align: Some(super::element::HAlign::Center),
                font: FontSpec {
                    weight: Some(FontWeight::REGULAR),
                    ..FontSpec::default()
                },
                margin: Some(MarginPart::ZERO),
                ..TextElement::default()
            })),
            subtitle: Element::Set(ink_text(TextElement {
                size_pt: Some(Length::Rel(0.85)),
                align: Some(super::element::HAlign::Center),
                margin: Some(MarginPart::ZERO),
                ..TextElement::default()
            })),
            caption: Element::Set(ink_text(TextElement {
                size_pt: Some(Length::Rel(0.9)),
                align: Some(super::element::HAlign::Center),
                margin: Some(MarginPart::ZERO),
                ..TextElement::default()
            })),
            footnote: Element::Set(ink_text(TextElement {
                size_pt: Some(Length::Rel(0.9)),
                align: Some(super::element::HAlign::Start),
                margin: Some(MarginPart::ZERO),
                ..TextElement::default()
            })),
            heading: TableHeading {
                all: TableCellTheme {
                    text: Element::Set(ink_text(TextElement::default())),
                    background: Element::Inherit,
                    padding: Some(block_padding().into()),
                },
                // gt bottom-aligns the heading block: a spanner sits
                // on its separator rule, a column label on the header
                // rule. Colour cascades from `heading.all`.
                spanner: TableCellTheme {
                    text: Element::Set(TextElement {
                        valign: Some(super::element::VAlign::Bottom),
                        ..TextElement::default()
                    }),
                    background: bottom_border(light(), 1.5),
                    padding: None,
                },
                // gt's column labels are neither bold nor shrunk,
                // and pad 5px on every side.
                column_label: TableCellTheme {
                    text: Element::Set(TextElement {
                        valign: Some(super::element::VAlign::Bottom),
                        ..TextElement::default()
                    }),
                    background: Element::Inherit,
                    padding: Some(label_padding().into()),
                },
                // gt's stub head is the stub's own column label —
                // normal weight like every column label,
                // bottom-aligned with its row.
                stub_head: TableCellTheme {
                    text: Element::Set(TextElement {
                        valign: Some(super::element::VAlign::Bottom),
                        ..TextElement::default()
                    }),
                    background: Element::Inherit,
                    padding: None,
                },
            },
            body: Alternating::new(TableCellTheme {
                text: Element::Set(ink_text(TextElement {
                    align: Some(super::element::HAlign::Start),
                    ..TextElement::default()
                })),
                background: Element::Inherit,
                padding: None,
            }),
            columns: Alternating::default(),
            // Stub cells right-align: row labels sit against the data
            // they name.
            stub: TableCellTheme {
                text: Element::Set(TextElement {
                    align: Some(super::element::HAlign::End),
                    ..TextElement::default()
                }),
                background: Element::Inherit,
                padding: None,
            },
            row_group: TableCellTheme {
                text: Element::Set(ink_text(TextElement {
                    align: Some(super::element::HAlign::Start),
                    ..TextElement::default()
                })),
                // The rule below a group label matches the row-group
                // separator above it: the next row sits in the same
                // group, so without the cell border only the thin
                // body interior would claim that edge.
                background: bottom_border(light(), 1.5),
                padding: None,
            },
            summary: TableCellTheme {
                text: Element::Set(ink_text(TextElement {
                    font: bold,
                    align: Some(super::element::HAlign::Start),
                    ..TextElement::default()
                })),
                background: Element::Inherit,
                padding: None,
            },
            // The grand summary reads as a summary; the double rule
            // that marks it lives in `rules.grand_summary.frame`.
            grand_summary: TableCellTheme::default(),
            rules: TableRules {
                all: RegionRules {
                    // gt frames the table's top and bottom in the
                    // darker grey; the sides are some region's own
                    // frame.
                    frame: frame(dark(), 1.5, [true, false, true, false]),
                    ..RegionRules::default()
                },
                header: RegionRules {
                    frame: frame(light(), 1.5, [false, false, true, false]),
                    ..RegionRules::default()
                },
                labels: RegionRules {
                    frame: frame(light(), 1.5, [false, false, true, false]),
                    ..RegionRules::default()
                },
                stub: RegionRules {
                    // gt's stub verticals are region rules: the
                    // stub|body edge is the frame's right side, drawn
                    // in light grey while the bottom falls through to
                    // the body's bottom border — the stub cascades
                    // through `body`. Only per-side fields are set: a
                    // scalar width or color here would re-anchor the
                    // unset sides to this layer instead of the body's.
                    vertical: Element::Set(LineElement {
                        color: Some(light()),
                        linewidth_pt: Some(Length::Abs(1.5)),
                        ..LineElement::default()
                    }),
                    frame: Element::Set(RectElement {
                        border_widths_pt: Some([
                            Some(Length::Abs(0.0)),
                            Some(Length::Abs(1.5)),
                            None,
                            Some(Length::Abs(0.0)),
                        ]),
                        border_colors: Some([None, Some(light()), None, None]),
                        ..RectElement::default()
                    }),
                    ..RegionRules::default()
                },
                body: RegionRules {
                    horizontal: Element::Set(LineElement {
                        color: Some(light()),
                        linewidth_pt: Some(Length::Abs(0.75)),
                        ..LineElement::default()
                    }),
                    // The body frame is sideless: gt draws no box
                    // around the body — the labels frame closes it
                    // above, and its bottom edge above the footnote
                    // block stays open.
                    frame: frame(light(), 0.0, [false; 4]),
                    ..RegionRules::default()
                },
                summary: RegionRules {
                    // gt draws nothing between summary rows: the
                    // body's hairline would cascade through, so the
                    // interior suppresses it with an explicit zero
                    // width — a `Set` of the user's still overrides.
                    horizontal: Element::Set(LineElement {
                        linewidth_pt: Some(Length::Abs(0.0)),
                        ..LineElement::default()
                    }),
                    // gt separates a summary run from the body with a
                    // 2px rule at each end. Only per-side fields are
                    // set, for the same reason as the stub's frame:
                    // the summary cascades through `body`, and a
                    // scalar here would re-anchor the unset sides.
                    frame: Element::Set(RectElement {
                        border_widths_pt: Some([
                            Some(Length::Abs(1.5)),
                            None,
                            Some(Length::Abs(1.5)),
                            None,
                        ]),
                        border_colors: Some([Some(light()), None, Some(light()), None]),
                        ..RectElement::default()
                    }),
                    ..RegionRules::default()
                },
                grand_summary: RegionRules {
                    // Nothing between grand summary rows either — the
                    // same explicit zero as the summary interior.
                    horizontal: Element::Set(LineElement {
                        linewidth_pt: Some(Length::Abs(0.0)),
                        ..LineElement::default()
                    }),
                    // gt marks a grand summary with a double 6px rule
                    // (4.5pt) at each end of the run. Per-side fields
                    // only — the cascade through `summary` re-anchors
                    // on scalars.
                    frame: Element::Set(RectElement {
                        border_widths_pt: Some([
                            Some(Length::Abs(4.5)),
                            None,
                            Some(Length::Abs(4.5)),
                            None,
                        ]),
                        border_colors: Some([Some(light()), None, Some(light()), None]),
                        border_styles: Some([
                            Some(super::element::LineStyle::Double),
                            None,
                            Some(super::element::LineStyle::Double),
                            None,
                        ]),
                        ..RectElement::default()
                    }),
                    ..RegionRules::default()
                },
                // gt has no rule around the caption; blank it so an
                // inherited frame can't claim those edges.
                footer: RegionRules {
                    frame: Element::Blank,
                    ..RegionRules::default()
                },
                // gt separates row groups with a 2px rule, heavier
                // than the body interior it pre-empts.
                row_group: RegionRules {
                    horizontal: Element::Set(LineElement {
                        color: Some(light()),
                        linewidth_pt: Some(Length::Abs(1.5)),
                        ..LineElement::default()
                    }),
                    ..RegionRules::default()
                },
            },
            cell_padding: body_padding(),
            title_padding: block_padding(),
            subtitle_padding: block_padding(),
            caption_padding: block_padding(),
            footnote_padding: block_padding(),
            halign: super::element::HAlign::Start,
            valign: super::element::VAlign::Top,
            // Adjacent spanner rules never touch, like a booktabs
            // `\cmidrule` trim: 6pt between them, 3pt in from the
            // table's outer edges.
            spanner_gap: Length::Abs(6.0),
        }
    }
}

impl Default for TableTheme {
    /// The ggplot2 `theme_gray()` look, matching [`PlotTheme`]'s
    /// default — title, subtitle and caption inherited from the
    /// theme's shared slots, so they read exactly like their plot
    /// counterparts; labels — stub cells, the stub head
    /// and column labels — in plain ink like legend titles, the stub
    /// cells right-aligned against the data they name; body
    /// cells filled grey92 like the panel with text at the tick
    /// labels' rel(0.8); row groups dressed as facet strips (grey85
    /// fill, grey10 text, white separators boxing the band); the body's
    /// rules — its interior, the stub separator and the summary
    /// frames — white like the grid lines, with the body's verticals
    /// pinned off and no frame around the body at all; spanner
    /// underlines and the grand-summary box in the
    /// strip's grey85; summary rows a lighter grey than the body; no
    /// other rules around the heading block and no outer table box.
    /// Every built-in theme variant derives its table from this and
    /// adjusts it the way it adjusts its plot; for gt's flat look —
    /// no fills, light-grey structural rules — use
    /// [`TableTheme::gt()`].
    ///
    /// [`PlotTheme`]: super::plot::PlotTheme
    fn default() -> Self {
        // Every grey references the palette's named ramp — the panel,
        // the strip and its text — so one `Palette::set_named`
        // re-levels the plot and this table together; the rules
        // reference the grid lines' color for the same reason.
        let panel = || ThemeColor::named("panel");
        // A shade lighter than the body: halfway from the panel level
        // to paper (grey96 against the default ramp), derived rather
        // than named so re-leveling `panel` moves the summary fill
        // with the body.
        let panel_light = || ThemeColor::mix(panel(), ThemeColor::Paper, 0.5);
        let strip = || ThemeColor::named("strip");
        let strip_text = || ThemeColor::named("strip_text");
        let grid = || ThemeColor::named("grid");
        let ink_text = |extra: TextElement| TextElement {
            color: Some(ThemeColor::Ink),
            ..extra
        };
        // A rule in the grid lines' color, of the given width.
        let grid_rule = |pt: f64| {
            Element::Set(LineElement {
                color: Some(grid()),
                linewidth_pt: Some(Length::Abs(pt)),
                ..LineElement::default()
            })
        };
        // A region frame claiming only the `on` sides, `[top, right,
        // bottom, left]`: both claims and suppressions are explicit,
        // so an unset side can't inherit the `all` frame's width.
        let frame = |pt: f64, on: [bool; 4]| {
            Element::Set(RectElement {
                color: Some(grid()),
                linewidth_pt: Some(Length::Abs(pt)),
                border_widths_pt: Some(on.map(|on| Some(Length::Abs(if on { pt } else { 0.0 })))),
                ..RectElement::default()
            })
        };
        Self {
            // The heading text slots inherit the theme's shared
            // title / subtitle / caption elements outright: same
            // size, weight, alignment and margins as their plot
            // counterparts.
            title: Element::Inherit,
            subtitle: Element::Inherit,
            caption: Element::Inherit,
            footnote: Element::Set(ink_text(TextElement {
                size_pt: Some(Length::Rel(0.9)),
                align: Some(super::element::HAlign::Start),
                margin: Some(MarginPart::ZERO),
                ..TextElement::default()
            })),
            heading: TableHeading {
                // Labels read like legend titles — plain ink, base
                // size — bottom-aligned onto the body below them.
                all: TableCellTheme {
                    text: Element::Set(ink_text(TextElement::default())),
                    background: Element::Inherit,
                    padding: Some(block_padding().into()),
                },
                spanner: TableCellTheme {
                    // Colour cascades from `heading.all`.
                    text: Element::Set(TextElement {
                        valign: Some(super::element::VAlign::Bottom),
                        ..TextElement::default()
                    }),
                    // A spanner sits on a rule in the strip's grey.
                    background: Element::Set(RectElement {
                        color: Some(strip()),
                        linewidth_pt: Some(Length::Abs(0.0)),
                        border_widths_pt: Some([None, None, Some(Length::Abs(1.5)), None]),
                        ..RectElement::default()
                    }),
                    padding: None,
                },
                column_label: TableCellTheme {
                    text: Element::Set(TextElement {
                        valign: Some(super::element::VAlign::Bottom),
                        ..TextElement::default()
                    }),
                    background: Element::Inherit,
                    padding: Some(label_padding().into()),
                },
                stub_head: TableCellTheme {
                    text: Element::Set(TextElement {
                        valign: Some(super::element::VAlign::Bottom),
                        ..TextElement::default()
                    }),
                    background: Element::Inherit,
                    padding: None,
                },
            },
            body: Alternating::new(TableCellTheme {
                // Body cells sit on the panel's grey92, their text at
                // the axis tick labels' rel(0.8).
                text: Element::Set(ink_text(TextElement {
                    size_pt: Some(Length::Rel(0.8)),
                    align: Some(super::element::HAlign::Start),
                    ..TextElement::default()
                })),
                background: Element::Set(RectElement {
                    fill: Some(panel()),
                    ..RectElement::default()
                }),
                padding: None,
            }),
            columns: Alternating::default(),
            // Stub cells right-align: row labels sit against the data
            // they name.
            stub: TableCellTheme {
                text: Element::Set(TextElement {
                    align: Some(super::element::HAlign::End),
                    ..TextElement::default()
                }),
                background: Element::Inherit,
                padding: None,
            },
            // Row groups are the table's facet strips: grey85 fill,
            // grey10 text at the body's size.
            row_group: TableCellTheme {
                text: Element::Set(TextElement {
                    size_pt: Some(Length::Rel(0.8)),
                    color: Some(strip_text()),
                    align: Some(super::element::HAlign::Start),
                    ..TextElement::default()
                }),
                background: Element::Set(RectElement {
                    fill: Some(strip()),
                    ..RectElement::default()
                }),
                padding: None,
            },
            summary: TableCellTheme {
                text: Element::Set(ink_text(TextElement {
                    font: FontSpec {
                        style: Some(super::font::FontStyle::Italic),
                        ..FontSpec::default()
                    },
                    align: Some(super::element::HAlign::Start),
                    ..TextElement::default()
                })),
                // Summary rows sit a shade lighter than the body —
                // halfway from the panel's grey to paper.
                background: Element::Set(RectElement {
                    fill: Some(panel_light()),
                    ..RectElement::default()
                }),
                padding: None,
            },
            grand_summary: TableCellTheme::default(),
            rules: TableRules {
                all: RegionRules {
                    // The outer box goes undrawn — theme_gray frames
                    // nothing — as an explicit zero-width frame rather
                    // than `Blank`, which would veto every region
                    // frame cascading through it.
                    frame: Element::Set(RectElement {
                        linewidth_pt: Some(Length::Abs(0.0)),
                        ..RectElement::default()
                    }),
                    ..RegionRules::default()
                },
                // Nothing rules the heading block off from the body:
                // both boxes are explicitly sideless.
                header: RegionRules {
                    frame: frame(0.0, [false; 4]),
                    ..RegionRules::default()
                },
                labels: RegionRules {
                    frame: frame(0.0, [false; 4]),
                    ..RegionRules::default()
                },
                stub: RegionRules {
                    // The stub's separator is a grid line: the
                    // stub|body edge is the frame's right side in
                    // white, while the bottom falls through to the
                    // body's bottom edge — the stub cascades through
                    // `body`. Only per-side fields are set: a scalar
                    // width or color here would re-anchor the unset
                    // sides to this layer instead of the body's.
                    vertical: grid_rule(1.5),
                    frame: Element::Set(RectElement {
                        border_widths_pt: Some([
                            Some(Length::Abs(0.0)),
                            Some(Length::Abs(1.5)),
                            None,
                            Some(Length::Abs(0.0)),
                        ]),
                        border_colors: Some([None, Some(grid()), None, None]),
                        ..RectElement::default()
                    }),
                    ..RegionRules::default()
                },
                body: RegionRules {
                    horizontal: grid_rule(0.75),
                    // The body's verticals are pinned to zero for the
                    // same reason the summary interiors are: an
                    // explicit `Set`, so nothing can inherit a
                    // vertical into the body later.
                    vertical: Element::Set(LineElement {
                        linewidth_pt: Some(Length::Abs(0.0)),
                        ..LineElement::default()
                    }),
                    // The body frame is sideless: no box around the
                    // body — the heading block is unruled too, and
                    // the body's bottom edge above the footer stays
                    // open.
                    frame: frame(0.0, [false; 4]),
                },
                summary: RegionRules {
                    // Nothing between summary rows: the body's
                    // hairline would cascade through, so the interior
                    // suppresses it with an explicit zero width — a
                    // `Set` of the user's still overrides. A white
                    // 2px rule at each end boxes the run. Per-side
                    // fields only — the cascade through `body`
                    // re-anchors on scalars.
                    horizontal: Element::Set(LineElement {
                        linewidth_pt: Some(Length::Abs(0.0)),
                        ..LineElement::default()
                    }),
                    frame: Element::Set(RectElement {
                        border_widths_pt: Some([
                            Some(Length::Abs(1.5)),
                            None,
                            Some(Length::Abs(1.5)),
                            None,
                        ]),
                        border_colors: Some([Some(grid()), None, Some(grid()), None]),
                        ..RectElement::default()
                    }),
                    ..RegionRules::default()
                },
                grand_summary: RegionRules {
                    horizontal: Element::Set(LineElement {
                        linewidth_pt: Some(Length::Abs(0.0)),
                        ..LineElement::default()
                    }),
                    // A grand summary run is boxed by a rule in the
                    // strip's grey at each end. Per-side fields only —
                    // the cascade through `summary` re-anchors on
                    // scalars.
                    frame: Element::Set(RectElement {
                        border_widths_pt: Some([
                            Some(Length::Abs(1.5)),
                            None,
                            Some(Length::Abs(1.5)),
                            None,
                        ]),
                        border_colors: Some([Some(strip()), None, Some(strip()), None]),
                        ..RectElement::default()
                    }),
                    ..RegionRules::default()
                },
                // Nothing rules the caption off from the body; blank
                // it so an inherited frame can't claim those edges.
                footer: RegionRules {
                    frame: Element::Blank,
                    ..RegionRules::default()
                },
                // A 2px white separator at each row-group boundary,
                // heavier than the body interior it pre-empts.
                row_group: RegionRules {
                    horizontal: grid_rule(1.5),
                    ..RegionRules::default()
                },
            },
            cell_padding: body_padding(),
            title_padding: block_padding(),
            subtitle_padding: block_padding(),
            caption_padding: block_padding(),
            footnote_padding: block_padding(),
            halign: super::element::HAlign::Start,
            valign: super::element::VAlign::Top,
            // Adjacent spanner rules never touch, like a booktabs
            // `\cmidrule` trim: 6pt between them, 3pt in from the
            // table's outer edges.
            spanner_gap: Length::Abs(6.0),
        }
    }
}

/// Cascade a chain of sparse `Element<T>` layers, given most
/// specific first, merging per field where several layers `Set`.
/// `Blank` at any layer short-circuits to `None` — it never falls
/// through.
fn cascade_layers<'a, T>(layers: impl IntoIterator<Item = &'a Element<T>>) -> Option<T>
where
    T: Clone + MergeOver + 'a,
{
    let mut acc: Option<T> = None;
    // The accumulated value merges *over* each less specific parent.
    for layer in layers {
        match layer {
            Element::Set(v) => {
                acc = Some(match acc {
                    Some(child) => child.merge_over(v),
                    None => v.clone(),
                });
            }
            Element::Blank => return None,
            Element::Inherit => {}
        }
    }
    acc
}

/// Per-field merge — `self` over `parent`. Implemented by the three
/// element types; equivalent to each type's own `cascade` method,
/// named for the layer walk so [`cascade_layers`] can stay generic.
pub(crate) trait MergeOver: Sized {
    /// Merge `self` over `parent`: `self`'s set fields win, unset
    /// fields fall through.
    fn merge_over(&self, parent: &Self) -> Self;
}

impl MergeOver for TextElement {
    fn merge_over(&self, parent: &Self) -> Self {
        self.cascade(parent)
    }
}

impl MergeOver for RectElement {
    fn merge_over(&self, parent: &Self) -> Self {
        self.cascade(parent)
    }
}

impl MergeOver for LineElement {
    fn merge_over(&self, parent: &Self) -> Self {
        self.cascade(parent)
    }
}

impl TableCellTheme {
    /// Cascade this cell theme over a parent, per element.
    /// `Blank` on either side hides; two `Inherit`s stay `Inherit` —
    /// collapsing them to `Blank` would turn "no opinion anywhere"
    /// into "hidden", the opposite of inheritance.
    fn over(&self, parent: &TableCellTheme) -> TableCellTheme {
        fn layer<T: Clone + MergeOver>(child: &Element<T>, parent: &Element<T>) -> Element<T> {
            if matches!(child, Element::Blank) || matches!(parent, Element::Blank) {
                return Element::Blank;
            }
            match cascade_layers([child, parent]) {
                Some(v) => Element::Set(v),
                None => Element::Inherit,
            }
        }
        TableCellTheme {
            text: layer(&self.text, &parent.text),
            background: layer(&self.background, &parent.background),
            padding: match (&self.padding, &parent.padding) {
                (Some(s), Some(p)) => Some(s.cascade(p)),
                (Some(s), None) => Some(*s),
                (None, p) => *p,
            },
        }
    }
}

impl TableTheme {
    /// Resolve a cell's style from its kind — the single entry point
    /// the table renderer reads. `body_col` is the cell's 0-based
    /// column ordinal among the non-stub columns, which only body
    /// cells read (column-striping parity; the first column after
    /// the stub is column 0). The cascade per kind:
    ///
    /// - heading kinds (spanner, column label, stub head): the kind's
    ///   `heading` layer → `heading.all`;
    /// - body: row parity → column parity → `body.all`;
    /// - stub: `stub` → row parity → `body.all`, so striping shows
    ///   through unless the stub sets a background;
    /// - row-group labels: `row_group` → `body.all`;
    /// - summary: `summary` → `body.all`; grand summary:
    ///   `grand_summary` → `summary` → `body.all`;
    ///
    /// each then through the theme's root elements and the concrete
    /// defaults. The four free-text kinds (title, subtitle, caption,
    /// footnote) resolve through [`Self::resolved_text_slot`] instead,
    /// carry no background, and take their padding from the matching
    /// `*_padding` field.
    pub fn resolved_cell(
        &self,
        kind: TableCellKind,
        body_col: usize,
        theme: &super::theme::Theme,
    ) -> ResolvedTableCells {
        let text_slot = |slot: &Element<TextElement>,
                         shared: &Element<TextElement>,
                         padding: Margin| ResolvedTableCells {
            text: Self::resolved_text_slot(slot, shared, theme),
            background: None,
            padding: Some(padding.into()),
        };
        let layer = match kind {
            TableCellKind::Title => {
                return text_slot(&self.title, &theme.title, self.title_padding)
            }
            TableCellKind::Subtitle => {
                return text_slot(&self.subtitle, &theme.subtitle, self.subtitle_padding)
            }
            TableCellKind::Caption => {
                return text_slot(&self.caption, &theme.caption, self.caption_padding)
            }
            TableCellKind::Footnote => {
                return text_slot(&self.footnote, &Element::Inherit, self.footnote_padding)
            }
            TableCellKind::Spanner => self.heading.spanner.over(&self.heading.all),
            TableCellKind::ColumnLabel => self.heading.column_label.over(&self.heading.all),
            TableCellKind::StubHead => self.heading.stub_head.over(&self.heading.all),
            TableCellKind::Body { row } => {
                let [all, row_parity] = self.body.layers(row);
                let [_, col_parity] = self.columns.layers(body_col);
                row_parity.over(&col_parity.over(all))
            }
            TableCellKind::Stub { row } => {
                let [all, parity] = self.body.layers(row);
                self.stub.over(&parity.over(all))
            }
            TableCellKind::RowGroup | TableCellKind::StubRowGroup => {
                self.row_group.over(&self.body.all)
            }
            TableCellKind::Summary { .. } => self.summary.over(&self.body.all),
            TableCellKind::GrandSummary { .. } => {
                self.grand_summary.over(&self.summary.over(&self.body.all))
            }
        };
        Self::resolve_through_roots(&layer, theme)
    }

    /// Resolve a region's interior separators, cascading the region
    /// slot over its ancestors' — the lineage walk from the region
    /// table, ending at `all` — and the result through the theme's
    /// root line. `None` means no rule is drawn there.
    fn resolved_interior(
        &self,
        region: RuleRegion,
        orientation: InteriorOrientation,
        theme: &super::theme::Theme,
    ) -> Option<LineElement> {
        let slot = |r: RuleRegion| {
            let rules = self.rules.region(r);
            match orientation {
                InteriorOrientation::Horizontal => &rules.horizontal,
                InteriorOrientation::Vertical => &rules.vertical,
            }
        };
        cascade_layers(region.lineage().map(slot))
            .map(|l| l.cascade(&theme.line).cascade(&line_concrete_defaults()))
    }

    /// Resolve any rule position to a concrete stroke. `None` means no
    /// rule is drawn there; a rule whose width resolves to zero is not
    /// drawn either.
    pub fn resolved_rule(
        &self,
        position: RulePosition,
        theme: &super::theme::Theme,
    ) -> Option<ResolvedRule> {
        match position {
            RulePosition::Frame(region, side) => self.resolved_frame_side(region, side, theme),
            RulePosition::Interior(region, orientation) => self
                .resolved_interior(region, orientation, theme)
                .map(|line| ResolvedRule {
                    color: line.color.expect("line defaults set a color"),
                    linewidth_pt: line.linewidth_pt.expect("line defaults set a width"),
                    linetype: line.linetype,
                    style: line.style.expect("line defaults set a style"),
                }),
        }
    }

    /// Resolve one side of a region's frame, cascading the region
    /// slot over its ancestors' frames — the lineage walk from the
    /// region table, ending at `all` — and the result through the
    /// theme's root rect. `None` means no rule is drawn there; a side
    /// whose width resolves to zero is not drawn either.
    fn resolved_frame_side(
        &self,
        region: RuleRegion,
        side: FrameSide,
        theme: &super::theme::Theme,
    ) -> Option<ResolvedRule> {
        Self::resolve_rect_side(
            region.lineage().map(|r| &self.rules.region(r).frame),
            side,
            theme,
        )
    }

    /// Per-side resolution for a rect-backed rule slot: the slot chain
    /// (most specific first) over the root rect, then the side's `border_widths_pt` entry
    /// over the rect's `linewidth_pt` over the root line and the
    /// concrete defaults — a frame is a rect stroked like a line, so
    /// its stroke fields terminate at the root line.
    fn resolve_rect_side<'a>(
        layers: impl IntoIterator<Item = &'a Element<RectElement>>,
        side: FrameSide,
        theme: &super::theme::Theme,
    ) -> Option<ResolvedRule> {
        let rect = cascade_layers(layers)?.cascade(&theme.rect);
        let defaults = theme.line.cascade(&line_concrete_defaults());
        let i = side.index();
        let linewidth_pt = rect.side_widths_pt()[i]
            .or(defaults.linewidth_pt)
            .expect("line defaults set a width");
        Some(ResolvedRule {
            color: rect.side_colors()[i]
                .clone()
                .or(defaults.color)
                .expect("defaults set a color"),
            linewidth_pt,
            linetype: rect.side_linetypes()[i].clone().or(defaults.linetype),
            style: rect.side_styles()[i]
                .or(defaults.style)
                .expect("defaults set a style"),
        })
    }

    /// Resolve one of the table's own text slots (title / subtitle /
    /// caption / footnote), cascading the slot over its shared
    /// counterpart on the theme — a table's title inherits the
    /// theme's title look unless the slot says otherwise — then the
    /// root text and the concrete text defaults. `None` when either
    /// layer is `Blank`. The footnote has no shared counterpart;
    /// pass `Element::Inherit` to cascade it from the root text
    /// alone.
    pub fn resolved_text_slot(
        slot: &Element<TextElement>,
        shared: &Element<TextElement>,
        theme: &super::theme::Theme,
    ) -> Option<TextElement> {
        if matches!(slot, Element::Blank) || matches!(shared, Element::Blank) {
            return None;
        }
        let parent = match shared {
            Element::Set(v) => v.cascade(&theme.text),
            Element::Inherit => theme.text.clone(),
            Element::Blank => unreachable!("Blank handled above"),
        };
        let merged = match slot {
            Element::Set(v) => v.cascade(&parent),
            Element::Inherit => parent,
            Element::Blank => unreachable!("Blank handled above"),
        };
        Some(merged.cascade(&text_concrete_defaults()))
    }

    /// Cascade an already-layered cell theme through the theme's
    /// root elements and the concrete defaults. The root rect is
    /// border- and fill-inert, so cascading a cell background through
    /// it only fills fields the layer left unset — never a fill or
    /// border the layer didn't ask for.
    fn resolve_through_roots(
        layer: &TableCellTheme,
        theme: &super::theme::Theme,
    ) -> ResolvedTableCells {
        let text = match &layer.text {
            Element::Blank => None,
            Element::Set(v) => Some(v.cascade(&theme.text).cascade(&text_concrete_defaults())),
            Element::Inherit => Some(theme.text.clone().cascade(&text_concrete_defaults())),
        };
        let background = match &layer.background {
            Element::Set(r) => Some(r.cascade(&theme.rect)),
            Element::Blank | Element::Inherit => None,
        };
        ResolvedTableCells {
            text,
            background,
            padding: layer.padding,
        }
    }
}

impl super::element::SparsePart for TableThemePart {
    fn merged_over(&self, base: &Self) -> Self {
        TableThemePart::merged_over(self, base)
    }
}
