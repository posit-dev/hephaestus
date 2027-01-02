// The theme editor: a collapsible sidebar showing the document's theme as a
// tree of elements, with their inheritance, a fuzzy filter, and editors that
// write back through `set_theme`.
//
// The tree is schema-driven: SCHEMA declares every editable node — its sidebar
// path, its location in the theme JSON, its kind (text / line / rect /
// scalar), and its inheritance chain. The tree's top-level order and nesting
// follow the theme YAML format (agalma's docs/theme-yaml.md): palette,
// scales, the root elements (with the markdown stylesheet, which restyles
// their glyphs), the chrome keys, then `plot` (panel, axis, legend, strip,
// geom) and `table` — so what the sidebar teaches carries over to
// hand-authoring a theme file.
//
// The wire format is serde's default representation of the theme types, so
// the shapes edited here are:
//
//   Element<T>   "Inherit" | "Blank" | { Set: T }
//   Length       { Abs: pt } | { Rel: multiplier }
//   ThemeColor   "Paper" | "Ink" | "Accent" | { Fixed: { components: [r,g,b,a] } }
//   Rotation     { Degrees: n } | "Along" | "Across"
//   Color        { components: [r, g, b, a] }   (0–1 floats)
//
// `rich_text` (the markdown stylesheet) is edited through the dedicated
// 'richtext' node kind — see RICH_TEXT_FIELDS and fillRichText. `locale` is
// absent from the schema, and the Rust side carries it over on `set_theme`.

import { schemaExtensions } from './yaml-schema.js';

const { invoke } = window.__TAURI__.core;

/** Edits are applied live, debounced so a dragged slider is one render. */
const APPLY_MS = 200;
/** The panel never needs more of the window than this, however wide the
 *  tree gets — past it, the tree scrolls horizontally. */
const MAX_PANEL_SHARE = 0.6;
/** Edits to one field within this window coalesce into one undo step. */
const COALESCE_MS = 1000;
/** How many undo steps the sidebar keeps. */
const HISTORY_LIMIT = 100;
/** The tree filter re-renders once typing pauses this long. */
const FILTER_MS = 120;
/** The URL schemes a label link may use: the destination lands in an
 *  exported SVG's `<a href>`, where anything else can run script or
 *  reach the local machine. */
const LINK_SCHEMES = ['http', 'https', 'mailto'];

// ─── Schema ───────────────────────────────────────────────────────────────

const CHANNELS = [
  ['x', 0],
  ['y', 1],
];
const SIDES = {
  x: [
    ['bottom', 0],
    ['top', 1],
  ],
  y: [
    ['left', 0],
    ['right', 1],
  ],
};

/** Root element each element kind ultimately cascades into. */
const ROOT_OF = { text: 'text', line: 'line', rect: 'rect' };

/** The header's visibility toggle, drawn small and stroked in currentColor. */
const EYE_SVG =
  '<svg viewBox="0 0 16 16" width="13" height="13" fill="none" stroke="currentColor" stroke-width="1.3">' +
  '<path d="M1.5 8C3 5 5.2 3.5 8 3.5S13 5 14.5 8C13 11 10.8 12.5 8 12.5S3 11 1.5 8Z"/>' +
  '<circle cx="8" cy="8" r="2"/></svg>';
const EYE_OFF_SVG =
  '<svg viewBox="0 0 16 16" width="13" height="13" fill="none" stroke="currentColor" stroke-width="1.3">' +
  '<path d="M1.5 8C3 5 5.2 3.5 8 3.5S13 5 14.5 8C13 11 10.8 12.5 8 12.5S3 11 1.5 8Z"/>' +
  '<circle cx="8" cy="8" r="2"/><path d="M3 13 13 3"/></svg>';

// Concrete fallbacks from the theme module's `*_concrete_defaults()`,
// duplicated here so the sidebar can show the value a fully-inherited field
// ends up with. If those change, these should too.
const CONCRETE = {
  text: {
    font: { family: null, weight: null, width: null, style: null, features: [], variations: [] },
    color: 'Ink',
    size_pt: { Abs: 11.0 },
    align: 'Center',
    valign: 'Middle',
    angle: { Degrees: 0.0 },
    lineheight: { Rel: 1.2 },
    tracking: { Abs: 0.0 },
    underline: false,
    strikethrough: false,
    margin: { top: { Abs: 0 }, right: { Abs: 0 }, bottom: { Abs: 0 }, left: { Abs: 0 } },
    text_stroke: null,
    text_linewidth_pt: { Abs: 1.0 },
    markdown: false,
  },
  line: {
    color: 'Ink',
    linewidth_pt: { Abs: 1.0 },
    linetype: [],
    cap: 'Butt',
    join: 'Miter',
  },
  rect: {
    fill: 'Paper',
    color: 'Ink',
    linewidth_pt: { Abs: 1.0 },
    linetype: [],
    corner_radius: { Abs: 0.0 },
  },
};

// Field editors per element kind. `key` is the field inside the element's
// Set value; dotted keys nest (font.weight). All are Option<> on the Rust
// side, so `null` means "inherit".
// Most-used typography first, niche last; related fields adjacent. Tiers:
// core face (family/size/weight/style/color), paragraph layout, inline
// decoration, variable-font internals, element behavior.
const TEXT_FIELDS = [
  { key: 'font.family', label: 'Font', type: 'fontfamily' },
  { key: 'size_pt', label: 'Size', type: 'length' },
  { key: 'font.weight', label: 'Weight', type: 'weight' },
  { key: 'font.style', label: 'Style', type: 'fontstyle' },
  { key: 'color', label: 'Color', type: 'color' },
  { key: 'align', label: 'Align', type: 'enum', options: ['Start', 'Center', 'End', 'Justify'] },
  { key: 'valign', label: 'V-align', type: 'enum', options: ['Top', 'Middle', 'Baseline', 'Bottom'] },
  { key: 'angle', label: 'Angle', type: 'rotation' },
  { key: 'lineheight', label: 'Line height', type: 'length' },
  { key: 'tracking', label: 'Tracking', type: 'length' },
  { key: 'underline', label: 'Underline', type: 'bool' },
  { key: 'strikethrough', label: 'Strikethrough', type: 'bool' },
  { key: 'text_stroke', label: 'Outline', type: 'color' },
  { key: 'text_linewidth_pt', label: 'Outline width', type: 'length' },
  {
    key: 'font.width',
    label: 'Width',
    type: 'enum',
    options: [
      'UltraCondensed',
      'ExtraCondensed',
      'Condensed',
      'SemiCondensed',
      'Normal',
      'SemiExpanded',
      'Expanded',
      'ExtraExpanded',
      'UltraExpanded',
    ],
  },
  { key: 'font.variations', label: 'Variations', type: 'variations' },
  { key: 'font.features', label: 'Features', type: 'features' },
  { key: 'margin', label: 'Margin', type: 'margin' },
  { key: 'markdown', label: 'Markdown', type: 'bool' },
  { key: 'filter', label: 'Filter', type: 'filter' },
];

const LINE_FIELDS = [
  { key: 'color', label: 'Color', type: 'color' },
  { key: 'linewidth_pt', label: 'Width', type: 'length' },
  { key: 'linetype', label: 'Dash', type: 'linetype' },
  { key: 'style', label: 'Style', type: 'enum', options: ['Single', 'Double'] },
  { key: 'cap', label: 'Cap', type: 'enum', options: ['Butt', 'Round', 'Square'] },
  { key: 'join', label: 'Join', type: 'enum', options: ['Bevel', 'Round', 'Miter'] },
  { key: 'filter', label: 'Filter', type: 'filter' },
];

const RECT_FIELDS = [
  { key: 'fill', label: 'Fill', type: 'color' },
  { key: 'color', label: 'Border', type: 'color' },
  { key: 'linewidth_pt', label: 'Border width', type: 'length' },
  { key: 'linetype', label: 'Border dash', type: 'linetype' },
  { key: 'style', label: 'Border style', type: 'enum', options: ['Single', 'Double'] },
  // Virtual field: the four per-side arrays (border_widths_pt,
  // border_colors, border_linetypes, border_styles) edited together in one
  // popover.
  { key: 'sides', label: 'Per-side borders', type: 'sides' },
  { key: 'corner_radius', label: 'Corner radius', type: 'length' },
  { key: 'filter', label: 'Filter', type: 'filter' },
];

const FIELDS_OF = { text: TEXT_FIELDS, line: LINE_FIELDS, rect: RECT_FIELDS };

/** A node's editable fields: its kind's list, narrowed when the node
 *  declares `fields` — panel's background and border are one rect each
 *  on the wire but only half of a rect's fields apply to either. */
function fieldsForNode(node) {
  const all = FIELDS_OF[node.kind];
  return node.fields ? all.filter((f) => node.fields.includes(f.key)) : all;
}

// ─── Rich text (markdown) stylesheet ────────────────────────────────────────
//
// The sheet is an open-ended map of selector name → StyleDelta, edited by a
// dedicated node kind: selectors are added and removed, and each field is
// simply unset (null) or set. Unlike element nodes there is no inheritance
// preview — a delta's fields compose along the markdown document structure
// at each draw site, so there is no fixed "inherited value" to point at.
// `seed` is what a field gets when its checkbox is first ticked.
//
// One StyleDelta field is deliberately not editable here:
//   skip_inherit  the grandparent-inheritance bitset — an advanced escape
//                 hatch, set from markup or code.
const RICH_TEXT_FIELDS = [
  // Glyph-level, mirroring TEXT_FIELDS' ordering: core face, spacing,
  // inline decoration, niche font internals.
  { key: 'family', label: 'Font family', type: 'text', seed: 'sans-serif' },
  { key: 'size', label: 'Size', type: 'richlength', seed: { Relative: 1 } },
  { key: 'weight', label: 'Weight', type: 'weight', seed: 700 },
  { key: 'italic', label: 'Italic', type: 'bool', seed: true },
  { key: 'color', label: 'Color', type: 'color', seed: 'Ink' },
  { key: 'tracking', label: 'Tracking (‰ em)', type: 'number', seed: 0, range: [-100, 100, 1] },
  { key: 'underline', label: 'Underline', type: 'bool', seed: true },
  { key: 'strikethrough', label: 'Strikethrough', type: 'bool', seed: true },
  { key: 'text_stroke', label: 'Outline', type: 'color', seed: 'Ink' },
  { key: 'text_stroke_width', label: 'Outline width', type: 'richlength', seed: { Pt: 1 } },
  { key: 'baseline', label: 'Baseline shift', type: 'richlength', seed: { Em: 0.5 } },
  { key: 'width', label: 'Width ratio', type: 'number', seed: 1, range: [0.5, 2, 0.01] },
  { key: 'features', label: 'Features', type: 'features', seed: [] },
  // Block-level.
  { key: 'lineheight', label: 'Line height', type: 'lineheight', seed: { Mult: 1.6 } },
  {
    key: 'align',
    label: 'Align',
    type: 'enum',
    options: ['Start', 'Center', 'End', 'Justify'],
    seed: 'Start',
  },
  {
    key: 'text_direction',
    label: 'Direction',
    type: 'enum',
    options: ['Auto', 'Ltr', 'Rtl'],
    seed: 'Auto',
  },
  { key: 'indent', label: 'Indent', type: 'richlength', seed: { Em: 1 } },
  { key: 'hanging', label: 'Hanging indent', type: 'richlength', seed: { Em: 1 } },
  {
    key: 'margin',
    label: 'Margin',
    type: 'richmargin',
    seed: { top: { Em: 0.5 }, right: { Pt: 0 }, bottom: { Em: 0.5 }, left: { Pt: 0 } },
  },
  {
    key: 'padding',
    label: 'Padding',
    type: 'richmargin',
    seed: { top: { Pt: 0 }, right: { Pt: 0 }, bottom: { Pt: 0 }, left: { Pt: 0 } },
  },
  { key: 'background', label: 'Background', type: 'color', seed: 'Paper' },
  { key: 'border_color', label: 'Border', type: 'color', seed: 'Ink' },
  {
    key: 'border_width',
    label: 'Border width',
    type: 'richmargin',
    seed: { top: { Pt: 0 }, right: { Pt: 0 }, bottom: { Pt: 0 }, left: { Pt: 0 } },
  },
  { key: 'border_radius', label: 'Border radius', type: 'richlength', seed: { Pt: 3 } },
  { key: 'border_type', label: 'Border dash', type: 'linetype', seed: [] },
  { key: 'bullet', label: 'Bullets', type: 'bullets', seed: ['•'] },
  { key: 'filter', label: 'Filter', type: 'filter', seed: null },
];

// The unit tabs a rich-length drill frame offers, mirroring the length
// picker's pt / ×parent / ×root strip: LengthSpec's four forms, and
// LineHeightSpec's three.
const RICH_LENGTH_UNITS = [
  ['Pt', 'pt'],
  ['Relative', '×parent'],
  ['Em', 'em'],
  ['Rem', 'rem'],
];
const LINE_HEIGHT_UNITS = [
  ['Mult', '×size'],
  ['Relative', '×parent'],
  ['Pt', 'pt'],
];

const CAP_JOIN = [
  { key: 'cap', label: 'Cap', type: 'enum', options: ['Butt', 'Round', 'Square'] },
  { key: 'join', label: 'Join', type: 'enum', options: ['Bevel', 'Round', 'Miter'] },
];

// ─── Per-side rect borders ────────────────────────────────────────────────
//
// A rect's border_widths_pt / border_colors / border_linetypes /
// border_styles are four parallel [top, right, bottom, left] arrays; the
// editor treats them as four side objects so a side drills into one frame.
// `null` on a side means "fall back to the rect's scalar border fields".
const SIDE_NAMES = ['Top', 'Right', 'Bottom', 'Left'];
const SIDE_PROPS = [
  ['width', 'border_widths_pt'],
  ['color', 'border_colors'],
  ['linetype', 'border_linetypes'],
  ['style', 'border_styles'],
];

/** A body's per-side arrays as four side objects, or null when no side
 *  overrides anything. */
function sidesFromBody(body) {
  if (body == null || typeof body !== 'object') return null;
  const sides = SIDE_NAMES.map(() => ({}));
  let any = false;
  for (const [prop, key] of SIDE_PROPS) {
    const arr = body[key];
    if (!Array.isArray(arr)) continue;
    arr.forEach((v, i) => {
      if (v != null && i < 4) {
        sides[i][prop] = v;
        any = true;
      }
    });
  }
  return any ? sides : null;
}

/** Write four side objects back into a body's three per-side arrays;
 *  an all-empty array becomes null (no overrides) rather than [null×4]. */
function sidesToBody(body, sides) {
  for (const [prop, key] of SIDE_PROPS) {
    const arr = sides.map((side) => side?.[prop] ?? null);
    body[key] = arr.every((v) => v == null) ? null : arr;
  }
}

/** The sides chip summary: the names of sides with any override. */
function sidesSummary(sides) {
  if (!Array.isArray(sides)) return '';
  const named = SIDE_NAMES.filter((_, i) => sideSummary(sides[i]) !== '');
  return named.join(', ');
}

/** One side's summary: its set properties joined ("1.5 pt · ink"). */
function sideSummary(side) {
  if (side == null || typeof side !== 'object') return '';
  return SIDE_PROPS.map(([prop]) => (side[prop] != null ? summarize(side[prop]) : null))
    .filter(Boolean)
    .join(' · ');
}

/** A fresh `Set` value for an element flipped out of Inherit. */
function emptyElement(kind) {
  if (kind === 'text') {
    return {
      font: { family: null, weight: null, width: null, style: null, features: [], variations: [] },
      color: null,
      size_pt: null,
      align: null,
      valign: null,
      angle: null,
      lineheight: null,
      tracking: null,
      underline: null,
      strikethrough: null,
      margin: null,
      text_stroke: null,
      text_linewidth_pt: null,
      markdown: null,
      filter: null,
    };
  }
  if (kind === 'line') {
    return {
      color: null,
      linewidth_pt: null,
      linetype: null,
      style: null,
      cap: null,
      join: null,
      filter: null,
    };
  }
  return {
    fill: null,
    color: null,
    linewidth_pt: null,
    linetype: null,
    style: null,
    border_widths_pt: null,
    border_colors: null,
    border_linetypes: null,
    border_styles: null,
    corner_radius: null,
    filter: null,
  };
}

// ─── Schema construction ──────────────────────────────────────────────────
//
// Every node: { path, label, kind, json, chain, children, scalar?, root? }.
// `json` is the key/index path inside the theme JSON; `chain` is the
// inheritance chain, most-specific parent first.

function buildSchema() {
  const byPath = new Map();

  function node(desc) {
    const n = { children: [], chain: [], ...desc };
    byPath.set(n.path, n);
    return n;
  }

  /**
   * Element node for a PerChannel / Sided container (json = [key]), plus its
   * per-channel (and per-side, when `sided`) descendants.
   */
  function elementNode(path, label, kind, json, chain, { sided = false } = {}) {
    // The node's own element is the container's `all` slot; `json` alone
    // addresses the PerChannel / Sided struct, not an Element<>.
    // `slot`: a cascade-container slot, which the override layer must
    // always carry (as Inherit when unset).
    const parent = node({ path, label, kind, json: [...json, 'all'], chain, slot: true });
    for (const [chName, ch] of CHANNELS) {
      const chPath = `${path}.${chName}`;
      const chNode = node({
        path: chPath,
        label: chName,
        kind,
        json: [...json, 'by_channel', ch],
        chain: [path, ...chain],
        slot: true,
      });
      parent.children.push(chNode);
      if (!sided) continue;
      for (const [sideName, side] of SIDES[chName]) {
        chNode.children.push(
          node({
            path: `${chPath}.${sideName}`,
            label: sideName,
            kind,
            json: [...json, 'by_channel_side', ch, side],
            chain: [chPath, path, ...chain],
            slot: true,
          }),
        );
      }
    }
    return parent;
  }

  const sections = [];

  // ── Palette ──
  // 'flat': the three anchors render as plain rows in the section's own
  // body — one expand, no per-color folding. The named map's entries live
  // in the document rather than the schema, so they render dynamically
  // (see fillNamed), like the rich-text selectors.
  const palette = node({ path: 'palette', label: 'Palette', kind: 'flat' });
  for (const [key, label] of [
    ['paper', 'Paper'],
    ['ink', 'Ink'],
    ['accent', 'Accent'],
  ]) {
    palette.children.push(
      node({
        path: `palette.${key}`,
        label,
        kind: 'scalar',
        json: ['palette', key],
        scalar: { type: 'paletteColor' },
      }),
    );
  }
  palette.children.push(
    node({ path: 'palette.named', label: 'Named colors', kind: 'named', json: ['palette', 'named'] }),
  );

  // ── Scales ──
  // `scales.<kind>.{discrete,continuous}` — the default value sequences a
  // scale falls back to. Each sequence is a list edited whole (see
  // fillSequence); `entry` is the editor spec for one entry, `seed` what an
  // added entry starts as.
  const scales = node({ path: 'scales', label: 'Scales', kind: 'section' });
  for (const [key, label, entry, seed] of [
    ['color', 'Color', { type: 'color' }, 'Accent'],
    ['shape', 'Shape', { type: 'shape' }, 'circle'],
    ['linetype', 'Linetype', { type: 'linetype' }, []],
    ['alpha', 'Alpha', { type: 'number', range: [0, 1, 0.05] }, 1],
    ['size', 'Size', { type: 'length' }, { Abs: 5 }],
    ['linewidth', 'Linewidth', { type: 'length' }, { Abs: 1 }],
  ]) {
    const group = node({ path: `scales.${key}`, label, kind: 'section' });
    for (const [scaleType, scaleLabel] of [
      ['discrete', 'Discrete'],
      ['continuous', 'Continuous'],
    ]) {
      group.children.push(
        node({
          path: `scales.${key}.${scaleType}`,
          label: scaleLabel,
          kind: 'sequence',
          json: ['scales', key, scaleType],
          entry,
          seed,
        }),
      );
    }
    scales.children.push(group);
  }

  // ── Root elements ──
  const roots = node({ path: 'root', label: 'Base elements', kind: 'section' });
  for (const [key, label] of [
    ['text', 'Text'],
    ['line', 'Line'],
    ['rect', 'Rect'],
  ]) {
    roots.children.push(
      node({ path: key, label, kind: key, json: [key], root: true }),
    );
  }

  // ── Chrome ──
  // The file's top-level chrome keys: title / subtitle / caption,
  // text_align_to, background, margin, padding. The node paths keep their
  // pick spellings (plot.title, …) so click-to-edit still lands here.
  const chrome = node({ path: 'chrome', label: 'Chrome', kind: 'section' });
  for (const [key, label] of [
    ['title', 'Title'],
    ['subtitle', 'Subtitle'],
    ['caption', 'Caption'],
  ]) {
    chrome.children.push(
      node({ path: `plot.${key}`, label, kind: 'text', json: [key], chain: ['text'] }),
    );
  }
  chrome.children.push(
    node({
      path: 'plot.text_align_to',
      label: 'Text aligned to',
      kind: 'scalar',
      json: ['text_align_to'],
      scalar: { type: 'enum', options: ['Panel', 'Edge'] },
    }),
    node({
      path: 'plot.background',
      label: 'Background',
      kind: 'rect',
      json: ['background'],
      chain: ['rect'],
    }),
    node({
      path: 'plot.margin',
      label: 'Margin',
      kind: 'scalar',
      json: ['margin'],
      scalar: { type: 'margin' },
    }),
    node({
      path: 'plot.padding',
      label: 'Padding',
      kind: 'scalar',
      json: ['padding'],
      scalar: { type: 'margin' },
    }),
  );

  // ── Panel ──
  const panel = node({ path: 'panel', label: 'Panel', kind: 'section' });
  panel.children.push(
    node({
      // Paints under the grid lines; its corner radius also rounds the
      // border and the clip.
      path: 'panel.background',
      label: 'Background',
      kind: 'rect',
      json: ['plot', 'panel_background'],
      chain: ['rect'],
      fields: ['fill', 'corner_radius', 'filter'],
    }),
    node({
      // Strokes over the grid lines. Only the stroke fields apply: the
      // outline takes its corner radius from the background.
      path: 'panel.border',
      label: 'Border',
      kind: 'rect',
      json: ['plot', 'panel_border'],
      chain: ['rect'],
      fields: ['color', 'linewidth_pt', 'linetype', 'style', 'filter'],
    }),
    // `panel.grid` groups the two grid channels, as in the file.
    node({
      path: 'panel.grid',
      label: 'Grid',
      kind: 'section',
      children: [
        elementNode('panel.grid.major', 'Major', 'line', ['plot', 'panel_grid_major'], ['line']),
        elementNode('panel.grid.minor', 'Minor', 'line', ['plot', 'panel_grid_minor'], ['line']),
      ],
    }),
  );

  // ── Axis ──
  // Layer-first, like the file's `plot.axis` map: `all`, then each channel,
  // then each side, every layer holding the whole AxisTheme. The field
  // nodes keep their pick-path spellings (axis.text.x.bottom) so
  // click-to-edit still lands here; only the display groups by layer.
  const axis = node({ path: 'axis', label: 'Axis', kind: 'section' });
  const AXIS_FIELDS = [
    { field: 'title', label: 'Title', kind: 'text' },
    { field: 'text', label: 'Tick labels', kind: 'text' },
    { field: 'line', label: 'Axis line', kind: 'line' },
    { field: 'ticks', label: 'Ticks', kind: 'line' },
    { field: 'ticks_minor', label: 'Minor ticks', kind: 'line' },
    { field: 'tick_length', label: 'Tick length', scalar: { type: 'length' } },
    { field: 'tick_length_minor', label: 'Minor tick length', scalar: { type: 'length' } },
    { field: 'tick_gap', label: 'Tick gap', scalar: { type: 'length' } },
    { field: 'title_gap', label: 'Title gap', scalar: { type: 'length' } },
    {
      field: 'title_location',
      label: 'Title location',
      scalar: { type: 'enum', options: ['Outside', 'Inside'] },
    },
    {
      field: 'label_location',
      label: 'Label location',
      scalar: { type: 'enum', options: ['Outside', 'Inside'] },
    },
  ];
  const AXIS_LAYERS = [
    { suffix: '', label: 'all', json: ['all'], parents: [] },
    { suffix: 'x', label: 'x', json: ['by_channel', 0], parents: [''] },
    { suffix: 'y', label: 'y', json: ['by_channel', 1], parents: [''] },
    { suffix: 'x.bottom', label: 'bottom', json: ['by_channel_side', 0, 0], parents: ['x', ''] },
    { suffix: 'x.top', label: 'top', json: ['by_channel_side', 0, 1], parents: ['x', ''] },
    { suffix: 'y.left', label: 'left', json: ['by_channel_side', 1, 0], parents: ['y', ''] },
    { suffix: 'y.right', label: 'right', json: ['by_channel_side', 1, 1], parents: ['y', ''] },
  ];
  const axisLayer = new Map();
  for (const layer of AXIS_LAYERS) {
    const group = node({
      path: layer.suffix ? `axis.${layer.suffix}` : 'axis.all',
      label: layer.label,
      kind: 'section',
    });
    axisLayer.set(layer.suffix, group);
    for (const f of AXIS_FIELDS) {
      const path = `axis.${f.field}${layer.suffix ? `.${layer.suffix}` : ''}`;
      const chain = layer.parents.map((p) => `axis.${f.field}${p ? `.${p}` : ''}`);
      group.children.push(
        f.kind
          ? node({
              path,
              label: f.label,
              kind: f.kind,
              json: ['plot', 'axis', ...layer.json, f.field],
              chain: [...chain, ROOT_OF[f.kind]],
            })
          : node({
              path,
              label: f.label,
              kind: 'scalar',
              json: ['plot', 'axis', ...layer.json, f.field],
              chain,
              scalar: f.scalar,
            }),
      );
    }
  }
  axis.children.push(axisLayer.get(''), axisLayer.get('x'), axisLayer.get('y'));
  axisLayer.get('x').children.push(axisLayer.get('x.bottom'), axisLayer.get('x.top'));
  axisLayer.get('y').children.push(axisLayer.get('y.left'), axisLayer.get('y.right'));

  // ── Legend ──
  // One LegendTheme's children, built against any JSON root: the base
  // legend at `plot.legend`, or a named variant at
  // `plot.legend_variants.<name>`. `make` is the node factory — the
  // registering `node()` for the static tree, a plain factory for the
  // variants, which are document data rather than schema. spacing/gap are
  // plot-level, not per-legend, so they stay out of the shared set.
  // The children group by aspect, like the table's Chrome/Placement
  // split: the legend's own furniture (title, background, margins), then
  // how it lays out, then the three content sections. `extraPlacement`
  // lets the base legend file its plot-level spacing scalars under
  // Placement too — they are not part of a LegendTheme, so variants get
  // Direction alone.
  function legendFields(make, pathPrefix, json, { extraPlacement = [] } = {}) {
    const chrome = make({ path: `${pathPrefix}.chrome`, label: 'Chrome', kind: 'section' });
    chrome.children.push(
      make({
        path: `${pathPrefix}.title`,
        label: 'Title',
        kind: 'text',
        json: [...json, 'title'],
        chain: ['axis.title', 'text'],
      }),
      make({
        path: `${pathPrefix}.background`,
        label: 'Background',
        kind: 'rect',
        json: [...json, 'background'],
        chain: ['rect'],
      }),
      make({
        path: `${pathPrefix}.margin`,
        label: 'Margin',
        kind: 'scalar',
        json: [...json, 'margin'],
        scalar: { type: 'margin' },
      }),
      make({
        path: `${pathPrefix}.padding`,
        label: 'Padding',
        kind: 'scalar',
        json: [...json, 'padding'],
        scalar: { type: 'margin' },
      }),
    );
    const placement = make({
      path: `${pathPrefix}.placement`,
      label: 'Placement',
      kind: 'section',
    });
    placement.children.push(
      make({
        path: `${pathPrefix}.direction`,
        label: 'Direction',
        kind: 'scalar',
        json: [...json, 'direction'],
        scalar: { type: 'enum', options: ['Auto', 'Horizontal', 'Vertical'] },
      }),
      ...extraPlacement,
    );
    const children = [chrome, placement];
    // A legend axis is an AxisTheme, but only the parts the legend's axis
    // renderer reads are editable: it never emits minor ticks (so
    // ticks_minor and tick_length_minor are dead), and a legend has no
    // axis title (so title, title_gap and title_location are too).
    const legendAxis = make({ path: `${pathPrefix}.axis`, label: 'Axis', kind: 'section' });
    for (const [field, label, kind] of [
      ['text', 'Labels', 'text'],
      ['line', 'Baseline', 'line'],
      ['ticks', 'Ticks', 'line'],
    ]) {
      legendAxis.children.push(
        make({
          path: `${pathPrefix}.axis.${field}`,
          label,
          kind,
          json: [...json, 'axis', field],
          chain: [ROOT_OF[kind]],
        }),
      );
    }
    for (const [field, label] of [
      ['tick_length', 'Tick length'],
      ['tick_gap', 'Label gap'],
    ]) {
      legendAxis.children.push(
        make({
          path: `${pathPrefix}.axis.${field}`,
          label,
          kind: 'scalar',
          json: [...json, 'axis', field],
          scalar: { type: 'length' },
        }),
      );
    }
    legendAxis.children.push(
      make({
        path: `${pathPrefix}.axis.label_location`,
        label: 'Label location',
        kind: 'scalar',
        json: [...json, 'axis', 'label_location'],
        scalar: { type: 'enum', options: ['Outside', 'Inside'] },
      }),
    );
    children.push(legendAxis);
    const key = make({ path: `${pathPrefix}.key`, label: 'Keys', kind: 'section' });
    key.children.push(
      make({
        path: `${pathPrefix}.key.frame`,
        label: 'Frame',
        kind: 'rect',
        json: [...json, 'key', 'frame'],
        chain: ['rect'],
      }),
    );
    for (const [field, label] of [
      ['width', 'Width'],
      ['height', 'Height'],
      ['spacing', 'Spacing'],
    ]) {
      key.children.push(
        make({
          path: `${pathPrefix}.key.${field}`,
          label,
          kind: 'scalar',
          json: [...json, 'key', field],
          scalar: { type: 'length' },
        }),
      );
    }
    children.push(key);
    const bar = make({ path: `${pathPrefix}.bar`, label: 'Colorbar', kind: 'section' });
    bar.children.push(
      make({
        path: `${pathPrefix}.bar.frame`,
        label: 'Outline',
        kind: 'rect',
        json: [...json, 'bar', 'frame'],
        chain: ['rect'],
      }),
      make({
        path: `${pathPrefix}.bar.length`,
        label: 'Length',
        kind: 'scalar',
        json: [...json, 'bar', 'length'],
        scalar: { type: 'length' },
      }),
      make({
        path: `${pathPrefix}.bar.width`,
        label: 'Width',
        kind: 'scalar',
        json: [...json, 'bar', 'width'],
        scalar: { type: 'length' },
      }),
    );
    children.push(bar);
    return children;
  }

  const legend = node({ path: 'legend', label: 'Legend', kind: 'section' });
  legend.children.push(
    ...legendFields(node, 'legend', ['plot', 'legend'], {
      extraPlacement: [
        node({
          path: 'legend.spacing',
          label: 'Spacing between legends',
          kind: 'scalar',
          json: ['plot', 'legend_spacing'],
          scalar: { type: 'length' },
        }),
        node({
          path: 'legend.gap',
          label: 'Panel gap',
          kind: 'scalar',
          json: ['plot', 'legend_gap'],
          scalar: { type: 'length' },
        }),
      ],
    }),
  );
  // Named variants: a legend opts into one by name, and it then replaces
  // the base legend wholesale. The entries live in the document, so the
  // node kind renders its children dynamically (see fillLVariants).
  legend.children.push(
    node({
      path: 'legend.variants',
      label: 'Variants',
      kind: 'lvariants',
      json: ['plot', 'legend_variants'],
    }),
  );

  // ── Strip (facet labels) ──
  const strip = node({ path: 'strip', label: 'Strip', kind: 'section' });
  strip.children.push(
    elementNode('strip.background', 'Background', 'rect', ['plot', 'strip_background'], ['rect'], {
      sided: true,
    }),
    elementNode('strip.text', 'Label', 'text', ['plot', 'strip_text'], ['text'], { sided: true }),
    node({
      path: 'strip.padding',
      label: 'Padding',
      kind: 'scalar',
      json: ['plot', 'strip_padding'],
      scalar: { type: 'margin' },
    }),
  );

  // ── Table ──
  // Mirrors TableTheme: the free-text slots, the cell cascades, the
  // per-region rules, and the layout scalars. Cell and rule chains follow
  // the cascade parents the theme module documents (heading kind over
  // heading all, parity over all, grand summary over summary, …). The
  // section paths double as the pick paths plot::pick::theme_path reports,
  // so click-to-edit lands here: 'table.cell' is the body cells section,
  // 'table.heading' the heading cascade.
  const table = node({ path: 'table', label: 'Table', kind: 'section' });
  // Grouping-only sections (their paths name no theme key): the four
  // free-text slots, the cell cascades, the rules, and the layout scalars.
  const slots = node({ path: 'table.slots', label: 'Chrome', kind: 'section' });
  // Each slot is a text element plus its own padding — as close to the
  // cell groups' Text/Background/Padding triad as the schema allows:
  // the free-text slots are not TableCellThemes, so they have no
  // background and their padding is a separate table key.
  for (const [key, label] of [
    ['title', 'Title'],
    ['subtitle', 'Subtitle'],
    ['caption', 'Caption'],
    ['footnote', 'Footnote'],
  ]) {
    const slot = node({ path: `table.slots.${key}`, label, kind: 'section' });
    slot.children.push(
      node({ path: `table.${key}`, label: 'Text', kind: 'text', json: ['table', key], chain: ['text'] }),
      node({
        path: `table.${key}_padding`,
        label: 'Padding',
        kind: 'scalar',
        json: ['table', `${key}_padding`],
        scalar: { type: 'margin' },
      }),
    );
    slots.children.push(slot);
  }
  table.children.push(slots);

  /** One TableCellTheme as a group: text, background, padding. `chain` is
   *  the cell groups this one cascades through, nearest first. */
  function cellGroup(path, label, json, chain) {
    const group = node({ path, label, kind: 'section' });
    group.children.push(
      node({
        path: `${path}.text`,
        label: 'Text',
        kind: 'text',
        json: [...json, 'text'],
        chain: [...chain.map((p) => `${p}.text`), 'text'],
      }),
      node({
        path: `${path}.background`,
        label: 'Background',
        kind: 'rect',
        json: [...json, 'background'],
        chain: [...chain.map((p) => `${p}.background`), 'rect'],
      }),
      node({
        path: `${path}.padding`,
        label: 'Padding',
        kind: 'scalar',
        json: [...json, 'padding'],
        chain: ['table.cell_padding'],
        scalar: { type: 'margin', nullable: true },
      }),
    );
    return group;
  }

  const heading = node({ path: 'table.heading', label: 'Heading', kind: 'section' });
  const spanner = cellGroup('table.heading.spanner', 'Spanner', ['table', 'heading', 'spanner'], [
    'table.heading.all',
  ]);
  // The gap trimmed between adjacent spanners is a spanner property,
  // not table layout.
  spanner.children.push(
    node({
      path: 'table.spanner_gap',
      label: 'Gap',
      kind: 'scalar',
      json: ['table', 'spanner_gap'],
      scalar: { type: 'length' },
    }),
  );
  heading.children.push(
    cellGroup('table.heading.all', 'All', ['table', 'heading', 'all'], []),
    spanner,
    cellGroup(
      'table.heading.column_label',
      'Column label',
      ['table', 'heading', 'column_label'],
      ['table.heading.all'],
    ),
    cellGroup('table.heading.stub_head', 'Stub head', ['table', 'heading', 'stub_head'], [
      'table.heading.all',
    ]),
  );
  const cells = node({ path: 'table.cells', label: 'Cells', kind: 'section' });
  table.children.push(cells);
  cells.children.push(heading);

  /** An Alternating<TableCellTheme>: all, plus the two parity layers. */
  function alternatingCells(path, label, json) {
    const group = node({ path, label, kind: 'section' });
    group.children.push(cellGroup(`${path}.all`, 'All', [...json, 'all'], []));
    for (const [parity, parityLabel] of [
      ['odd', 'Odd'],
      ['even', 'Even'],
    ]) {
      group.children.push(
        cellGroup(`${path}.${parity}`, parityLabel, [...json, parity], [`${path}.all`]),
      );
    }
    return group;
  }

  cells.children.push(
    // The base padding every cell group's own Padding inherits from.
    node({
      path: 'table.cell_padding',
      label: 'Cell padding',
      kind: 'scalar',
      json: ['table', 'cell_padding'],
      scalar: { type: 'margin' },
    }),
    alternatingCells('table.cell', 'Body rows', ['table', 'body']),
    alternatingCells('table.columns', 'Body columns', ['table', 'columns']),
    cellGroup('table.stub', 'Stub cells', ['table', 'stub'], ['table.cell.all']),
    cellGroup('table.row_group', 'Row group labels', ['table', 'row_group'], ['table.cell.all']),
    cellGroup('table.summary', 'Summary cells', ['table', 'summary'], ['table.cell.all']),
    cellGroup('table.grand_summary', 'Grand summary cells', ['table', 'grand_summary'], [
      'table.summary',
      'table.cell.all',
    ]),
  );

  // Region parents, from the theme module's region table: header/labels/
  // body/footer over all, stub/summary/row-group over body, grand summary
  // over summary.
  const rules = node({ path: 'table.rules', label: 'Rules', kind: 'section' });
  for (const [key, label, parents] of [
    ['all', 'Whole table', []],
    ['header', 'Header', ['all']],
    ['labels', 'Column labels', ['all']],
    ['stub', 'Stub', ['body']],
    ['body', 'Body', ['all']],
    ['summary', 'Summary', ['body']],
    ['grand_summary', 'Grand summary', ['summary', 'body']],
    ['footer', 'Footer', ['all']],
    ['row_group', 'Row group separator', ['body']],
  ]) {
    const rPath = `table.rules.${key}`;
    const chain = parents.map((p) => `table.rules.${p}`);
    const group = node({ path: rPath, label, kind: 'section' });
    group.children.push(
      node({
        path: `${rPath}.horizontal`,
        label: 'Row rules',
        kind: 'line',
        json: ['table', 'rules', key, 'horizontal'],
        chain: [...chain.map((p) => `${p}.horizontal`), 'line'],
      }),
      node({
        path: `${rPath}.vertical`,
        label: 'Column rules',
        kind: 'line',
        json: ['table', 'rules', key, 'vertical'],
        chain: [...chain.map((p) => `${p}.vertical`), 'line'],
      }),
      node({
        // A rule frame only strokes — its fill fields paint nothing,
        // like the panel border's.
        path: `${rPath}.frame`,
        label: 'Frame',
        kind: 'rect',
        json: ['table', 'rules', key, 'frame'],
        chain: [...chain.map((p) => `${p}.frame`), 'rect'],
        fields: ['color', 'linewidth_pt', 'linetype', 'style', 'filter'],
      }),
    );
    rules.children.push(group);
  }
  table.children.push(rules);

  const layout = node({ path: 'table.layout', label: 'Placement', kind: 'section' });
  layout.children.push(
    node({
      path: 'table.halign',
      label: 'Horizontal align',
      kind: 'scalar',
      json: ['table', 'halign'],
      scalar: { type: 'enum', options: ['Start', 'Center', 'End', 'Justify'] },
    }),
    node({
      path: 'table.valign',
      label: 'Vertical align',
      kind: 'scalar',
      json: ['table', 'valign'],
      scalar: { type: 'enum', options: ['Top', 'Middle', 'Baseline', 'Bottom'] },
    }),
  );
  table.children.push(layout);

  // ── Rich text (markdown) ──
  // Selector names live in the document, not the schema, so this node kind
  // renders its children dynamically (see fillRichText).
  const richText = node({
    path: 'richtext',
    label: 'Rich text (markdown)',
    kind: 'richtext',
    json: ['rich_text'],
  });

  // ── Geom defaults ──
  const geom = node({ path: 'geom', label: 'Geom defaults', kind: 'section' });
  const strokeOnly = [
    { key: 'stroke', label: 'Stroke', type: 'color', nullable: true },
    { key: 'linewidth_pt', label: 'Width', type: 'pt', range: [0, 10, 0.05] },
    ...CAP_JOIN,
  ];
  const fillStroke = [
    { key: 'fill', label: 'Fill', type: 'color', nullable: true },
    { key: 'stroke', label: 'Stroke', type: 'color', nullable: true },
    { key: 'linewidth_pt', label: 'Border width', type: 'pt', range: [0, 10, 0.05] },
    ...CAP_JOIN,
  ];
  // TextDefaults' tracking, decorations, glyph outline, background rect, and
  // the markdown switch — ordered like TEXT_FIELDS' tiers: spacing, inline
  // decoration, the background box, element behavior.
  const textExtras = [
    { key: 'tracking', label: 'Tracking (1/1000 em)', type: 'number', range: [-100, 100, 1] },
    { key: 'underline', label: 'Underline', type: 'plainbool' },
    { key: 'strikethrough', label: 'Strikethrough', type: 'plainbool' },
    { key: 'text_stroke', label: 'Glyph outline', type: 'color', nullable: true },
    { key: 'text_linewidth_pt', label: 'Glyph outline width', type: 'pt', range: [0, 10, 0.05] },
    { key: 'bg_fill', label: 'Background', type: 'color', nullable: true },
    { key: 'bg_stroke', label: 'Background border', type: 'color', nullable: true },
    { key: 'bg_linewidth_pt', label: 'Background border width', type: 'pt', range: [0, 10, 0.05] },
  ];
  const geomGroups = [
    [
      'point',
      'Point',
      [
        { key: 'size_pt', label: 'Size', type: 'pt', range: [0, 36, 0.5] },
        { key: 'shape', label: 'Shape', type: 'shape' },
        { key: 'fill', label: 'Fill', type: 'color', nullable: true },
        { key: 'stroke', label: 'Stroke', type: 'color', nullable: true },
        { key: 'stroke_width_pt', label: 'Stroke width', type: 'pt', range: [0, 10, 0.05] },
        { key: 'marker_outline_pt', label: 'Marker outline', type: 'pt', range: [0, 10, 0.05] },
      ],
    ],
    ['line', 'Line', strokeOnly],
    ['polygon', 'Polygon', fillStroke],
    [
      'text',
      'Text',
      [
        { key: 'font.family', label: 'Font', type: 'fontfamily' },
        { key: 'size_pt', label: 'Size', type: 'pt', range: [0, 36, 0.5] },
        { key: 'font.weight', label: 'Weight', type: 'weight' },
        { key: 'font.style', label: 'Style', type: 'fontstyle' },
        { key: 'fill', label: 'Fill', type: 'color', nullable: true },
        { key: 'anchor_x', label: 'Anchor x', type: 'number', range: [0, 1, 0.01] },
        { key: 'anchor_y', label: 'Anchor y', type: 'number', range: [0, 1, 0.01] },
        ...textExtras,
        {
          key: 'font.width',
          label: 'Width',
          type: 'enum',
          options: [
            'UltraCondensed',
            'ExtraCondensed',
            'Condensed',
            'SemiCondensed',
            'Normal',
            'SemiExpanded',
            'Expanded',
            'ExtraExpanded',
            'UltraExpanded',
          ],
        },
        { key: 'font.variations', label: 'Variations', type: 'variations' },
        { key: 'font.features', label: 'Features', type: 'features' },
        { key: 'markdown', label: 'Markdown', type: 'plainbool' },
      ],
    ],
  ];
  for (const [key, label, fields] of geomGroups) {
    // 'flat': the fields render as plain rows in the group's own body rather
    // than nesting a collapsible node per field.
    const group = node({ path: `geom.${key}`, label, kind: 'flat' });
    for (const field of fields) {
      group.children.push(
        node({
          path: `geom.${key}.${field.key}`,
          label: field.label,
          kind: 'scalar',
          json: ['plot', 'geom', key, ...field.key.split('.')],
          scalar: field,
        }),
      );
    }
    geom.children.push(group);
  }

  // ── Plot ──
  // The file's `plot:` map: panel, axis, legend, strip and the geom
  // defaults nest under it there, so they nest under it here.
  const plot = node({ path: 'plot', label: 'Plot', kind: 'section' });
  plot.children.push(panel, axis, legend, strip, geom);

  // The markdown stylesheet is a top-level key in the file; the sidebar
  // groups it with the base elements whose glyphs it restyles.
  roots.children.push(richText);

  // Top-level order follows the YAML document: palette, scales, the root
  // elements (with rich text), the chrome keys, plot, table.
  sections.push(palette, scales, roots, chrome, plot, table);

  return { sections, byPath, legendFields };
}

// ─── Value helpers ────────────────────────────────────────────────────────

function getAt(obj, loc) {
  for (const key of loc) {
    if (obj == null) return undefined;
    obj = obj[key];
  }
  return obj;
}

function setAt(obj, loc, value) {
  for (const key of loc.slice(0, -1)) obj = obj[key];
  obj[loc[loc.length - 1]] = value;
}

/**
 * Remove the key at `loc`, pruning ancestors left empty. Only sparse
 * layers (a patch's ThemePart) delete; cloned concrete containers always
 * keep their keys, so the prune stops at the first non-empty parent.
 */
function deleteAt(obj, loc) {
  const stack = [];
  let cur = obj;
  for (const key of loc.slice(0, -1)) {
    stack.push([cur, key]);
    cur = cur?.[key];
    if (cur == null) return;
  }
  delete cur[loc[loc.length - 1]];
  for (let i = stack.length - 1; i >= 0; i--) {
    const [parent, key] = stack[i];
    const child = parent[key];
    if (child && typeof child === 'object' && !Array.isArray(child) && Object.keys(child).length === 0) {
      delete parent[key];
    } else {
      break;
    }
  }
}

/**
 * True for the font features/variations fields: both are plain Vec<> on the
 * Rust side — merged with the parent by tag — so the wire carries them as
 * `[]` rather than null, and "unset" for them means an empty list. Every
 * place that reads "does this field have a value" goes through this.
 */
function isVecField(field) {
  return field.type === 'features' || field.type === 'variations';
}

/** A field's stored value read as set-or-unset: empty lists on a Vec field
 *  count as unset. */
function fieldIsUnset(field, value) {
  return value == null || (isVecField(field) && Array.isArray(value) && value.length === 0);
}

/** True when every field of an element body is unset (dotted font keys read
 *  null whether the font itself or just the subfield is missing). */
function bodyIsEmpty(kind, body) {
  if (body == null || typeof body !== 'object') return true;
  return FIELDS_OF[kind].every((field) => {
    // The sides field is virtual; its truth lives in the per-side arrays.
    const value = field.type === 'sides' ? sidesFromBody(body) : fieldGet(body, field.key);
    return fieldIsUnset(field, value);
  });
}

/** True when a JSON value is an Element<>: Inherit, Blank or `{ Set }`. */
function isElementValue(value) {
  return (
    value === 'Inherit' ||
    value === 'Blank' ||
    (value != null && typeof value === 'object' && !Array.isArray(value) && 'Set' in value)
  );
}

/**
 * The emptiest override-layer value that still deserializes as the part type
 * at `loc`, given the document's concrete value there. Part types are sparse,
 * with three exceptions kept here: cascade containers (PerChannel / Sided /
 * PerAxis, recognisable by their `all` slot) need every slot present, which
 * for an Element is `Inherit` — "keep the base" inside a container; a font is
 * the same FontSpec in both layers; and text geom defaults need `font_clear`.
 */
function partSkeleton(loc, doc) {
  const key = loc[loc.length - 1];
  if (loc.join('.') === 'plot.geom.text') return { font_clear: [] };
  if (key === 'font' && doc != null) return structuredClone(doc);
  if (isElementValue(doc)) return 'Inherit';
  if (Array.isArray(doc)) return doc.map((child, i) => partSkeleton([...loc, i], child));
  if (doc != null && typeof doc === 'object' && 'all' in doc) {
    return Object.fromEntries(
      Object.entries(doc).map(([k, child]) => [k, partSkeleton([...loc, k], child)]),
    );
  }
  return {};
}

/** A human name for a label field path, for placeholder affordances and
 *  editor placeholders: ["axis","left"] → "Axis title (left)". */
/** Two slots are the same one when scope and Labels-JSON path agree. */
function sameField(a, b) {
  return (
    (a.scope ?? null) === (b.scope ?? null) &&
    a.field.length === b.field.length &&
    a.field.every((part, i) => part === b.field[i])
  );
}

function slotLabel(field) {
  const names = { title: 'Title', subtitle: 'Subtitle', caption: 'Caption' };
  if (field[0] === 'axis') return `Axis title (${field[1]})`;
  if (field[0] === 'axis_ids') return 'Axis title';
  if (field[0] === 'legends') return 'Legend title';
  if (field[0] === 'tables') {
    if (field[2] === 'columns') return 'Column label';
    if (field[2] === 'spanners') return 'Spanner';
    if (field[2] === 'stub_head') return 'Stub head';
    return `Table ${field[2]}`;
  }
  return names[field[0]] ?? field[field.length - 1];
}

/** The state of an Element<> value: "Inherit" | "Blank" | "Set". A null or
 *  absent value — possible only in a patch's sparse override layer — is
 *  Inherit. */
function elementState(value) {
  if (value == null) return 'Inherit';
  if (value === 'Inherit') return 'Inherit';
  if (value === 'Blank') return 'Blank';
  if (value && typeof value === 'object' && 'Set' in value) return 'Set';
  return 'Set'; // root elements are bare T, always concrete
}

function elementBody(value) {
  return elementState(value) === 'Set' && value && 'Set' in value ? value.Set : value;
}

/** Read `fieldKey` (possibly dotted) out of an element body. */
function fieldGet(body, fieldKey) {
  for (const part of fieldKey.split('.')) {
    if (body == null) return undefined;
    body = body[part];
  }
  return body;
}

function fieldSet(body, fieldKey, value) {
  const parts = fieldKey.split('.');
  for (const part of parts.slice(0, -1)) body = body[part];
  body[parts[parts.length - 1]] = value;
}

/** The selector names agalma's default style sheet populates — the
 *  class menu offers only the sheet's *custom* entries. Mirrors the
 *  reserved set in agalma's `rich::sheet` (see verify.mjs, which
 *  checks the two in lockstep). */
const RESERVED_SHEET_KEYS = new Set([
  'base',
  'em',
  'strong',
  'underline',
  'del',
  'code',
  'code_block',
  'sup',
  'sub',
  'link',
  'outline',
  'h1',
  'h2',
  'h3',
  'h4',
  'h5',
  'h6',
  'paragraph',
  'block_quote',
  'list',
  'list_ordered',
  'list_item',
  'list_item_body',
  'hr',
  'img',
  'broken_image',
]);

/** A one-line summary of a style-sheet delta for the class menu —
 *  the set fields' names, since the menu rows share the class's name. */
function richDeltaSummary(delta) {
  if (!delta || typeof delta !== 'object') return '';
  const parts = [];
  for (const field of RICH_TEXT_FIELDS) {
    const value = delta[field.key];
    if (value === null || value === undefined) continue;
    parts.push(field.label.toLowerCase().replace(/ \(.*/, ''));
  }
  return parts.join(', ');
}

// ─── Color conversion ─────────────────────────────────────────────────────

/** The colour names a markdown colour span accepts — the CSS named
 *  colours, exactly the set agalma's `css::css_color` resolves (grey
 *  and aqua/cyan aliases included). */
const CSS_COLOR_NAMES = [
  'aliceblue', 'antiquewhite', 'aqua', 'aquamarine', 'azure', 'beige', 'bisque',
  'black', 'blanchedalmond', 'blue', 'blueviolet', 'brown', 'burlywood',
  'cadetblue', 'chartreuse', 'chocolate', 'coral', 'cornflowerblue', 'cornsilk',
  'crimson', 'cyan', 'darkblue', 'darkcyan', 'darkgoldenrod', 'darkgray',
  'darkgreen', 'darkgrey', 'darkkhaki', 'darkmagenta', 'darkolivegreen',
  'darkorange', 'darkorchid', 'darkred', 'darksalmon', 'darkseagreen',
  'darkslateblue', 'darkslategray', 'darkslategrey', 'darkturquoise',
  'darkviolet', 'deeppink', 'deepskyblue', 'dimgray', 'dimgrey', 'dodgerblue',
  'firebrick', 'floralwhite', 'forestgreen', 'fuchsia', 'gainsboro',
  'ghostwhite', 'gold', 'goldenrod', 'gray', 'green', 'greenyellow', 'grey',
  'honeydew', 'hotpink', 'indianred', 'indigo', 'ivory', 'khaki', 'lavender',
  'lavenderblush', 'lawngreen', 'lemonchiffon', 'lightblue', 'lightcoral',
  'lightcyan', 'lightgoldenrodyellow', 'lightgray', 'lightgreen', 'lightgrey',
  'lightpink', 'lightsalmon', 'lightseagreen', 'lightskyblue', 'lightslategray',
  'lightslategrey', 'lightsteelblue', 'lightyellow', 'lime', 'limegreen',
  'linen', 'magenta', 'maroon', 'mediumaquamarine', 'mediumblue',
  'mediumorchid', 'mediumpurple', 'mediumseagreen', 'mediumslateblue',
  'mediumspringgreen', 'mediumturquoise', 'mediumvioletred', 'midnightblue',
  'mintcream', 'mistyrose', 'moccasin', 'navajowhite', 'navy', 'oldlace',
  'olive', 'olivedrab', 'orange', 'orangered', 'orchid', 'palegoldenrod',
  'palegreen', 'paleturquoise', 'palevioletred', 'papayawhip', 'peachpuff',
  'peru', 'pink', 'plum', 'powderblue', 'purple', 'rebeccapurple', 'red',
  'rosybrown', 'royalblue', 'saddlebrown', 'salmon', 'sandybrown', 'seagreen',
  'seashell', 'sienna', 'silver', 'skyblue', 'slateblue', 'slategray',
  'slategrey', 'snow', 'springgreen', 'steelblue', 'tan', 'teal', 'thistle',
  'tomato', 'turquoise', 'violet', 'wheat', 'white', 'whitesmoke', 'yellow',
  'yellowgreen',
];


function componentsToHex(components) {
  const [r, g, b] = components;
  const hex = (v) =>
    Math.round(Math.max(0, Math.min(1, v)) * 255)
      .toString(16)
      .padStart(2, '0');
  return `#${hex(r)}${hex(g)}${hex(b)}`;
}

function hexToComponents(hex) {
  const n = parseInt(hex.slice(1), 16);
  return [((n >> 16) & 255) / 255, ((n >> 8) & 255) / 255, (n & 255) / 255, 1.0];
}

/** Short human summary of a field value, for inheritance previews. */
function summarize(value) {
  if (value == null) return '—';
  if (typeof value === 'boolean') return value ? 'on' : 'off';
  if (typeof value === 'number') return String(Math.round(value * 100) / 100);
  if (typeof value === 'string') return value;
  if (Array.isArray(value)) {
    // A linetype's steps read as "4 2"; a font-family chain as the names.
    if (value.every((step) => 'Dash' in step || 'Gap' in step || 'Marker' in step))
      return linetypeSummary(value);
    if (value.every((entry) => 'Named' in entry || 'Generic' in entry))
      return value.map(familyEntrySpelling).join(', ');
    // OpenType feature/variation entries.
    if (value.every((entry) => Array.isArray(entry.tag) && 'value' in entry))
      return tagListSummary(value);
    return JSON.stringify(value);
  }
  if ('Abs' in value) return `${round(value.Abs)} pt`;
  if ('Rel' in value) return `${round(value.Rel)}×`;
  // LengthSpec / LineHeightSpec, the rich-text length forms.
  if ('Pt' in value) return `${round(value.Pt)} pt`;
  if ('Em' in value) return `${round(value.Em)} em`;
  if ('Rem' in value) return `${round(value.Rem)} rem`;
  if ('Relative' in value) return `${round(value.Relative)}×`;
  if ('Mult' in value) return `${round(value.Mult)}×`;
  if ('Anchored' in value)
    return `${round(value.Anchored[1])}× ${LENGTH_ANCHOR_LABELS[value.Anchored[0]] ?? value.Anchored[0]}`;
  if ('Degrees' in value) return `${round(value.Degrees)}°`;
  if ('Oblique' in value) return `Oblique ${round(value.Oblique)}°`;
  if ('Fixed' in value) return componentsToHex(value.Fixed.components);
  if ('Mix' in value)
    return `${summarize(value.Mix[0])}↔${summarize(value.Mix[1])} ${round(value.Mix[2])}`;
  if ('Alpha' in value) return `${summarize(value.Alpha[0])} α${round(value.Alpha[1])}`;
  if ('components' in value) return componentsToHex(value.components);
  // A ThemeColor's `Named` is a single color name.
  if ('Named' in value) return value.Named;
  if ('Contrast' in value)
    return `contrast(${summarize(value.Contrast[0])}, ${summarize(value.Contrast[1])})`;
  // A filter: its kind, with the blur's reach as the one useful parameter.
  if ('Single' in value) return filterSummary(value.Single);
  if ('Graph' in value) return 'filter graph';
  // A four-sided spacing: one token when the sides agree, all four when not.
  if ('top' in value) {
    const sides = [value.top, value.right, value.bottom, value.left].map((side) =>
      summarize(side),
    );
    return sides.every((side) => side === sides[0]) ? sides[0] : sides.join(' ');
  }
  return JSON.stringify(value);
}

function round(n) {
  return Math.round(n * 1000) / 1000;
}

/** The chip key a rich-text selector is found under after a re-render. */
function richTextChipKey(scope, name) {
  return `richsel:${scope}:${name}`;
}

// The filter kinds the editor offers, with each kind's seed body. Switching
// kinds carries over the fields they share (blur, color, the offsets).
// `Graph` filters stay out of reach: no renderer executes one, so the
// picker edits single primitives only.
const FILTER_KINDS = [
  ['GaussianBlur', 'Blur', { std_dev: { Abs: 2 } }],
  [
    'DropShadow',
    'Drop shadow',
    { dx: { Abs: 2 }, dy: { Abs: 2 }, std_dev: { Abs: 4 }, color: 'Ink' },
  ],
  [
    'DropShadowOnly',
    'Glow',
    { dx: { Abs: 0 }, dy: { Abs: 0 }, std_dev: { Abs: 4 }, color: 'Accent' },
  ],
  ['InnerGlow', 'Inner glow', { width: { Abs: 2 }, std_dev: { Abs: 2 }, color: 'Accent' }],
];
const FILTER_KIND_DEFAULTS = Object.fromEntries(
  FILTER_KINDS.map(([kind, , defaults]) => [kind, defaults]),
);

/** A one-line summary of a filter primitive's body — "blur 2 pt", "glow". */
function filterSummary(primitive) {
  if (primitive == null || typeof primitive !== 'object') return '—';
  if ('GaussianBlur' in primitive)
    return `blur ${summarize(primitive.GaussianBlur.std_dev)}`;
  if ('DropShadow' in primitive) return 'drop shadow';
  if ('DropShadowOnly' in primitive) return 'glow';
  if ('InnerGlow' in primitive) return 'inner glow';
  return 'filter';
}

// ─── Fuzzy filter ─────────────────────────────────────────────────────────

/** Subsequence match; returns matched character indices or null. */
function fuzzyMatch(text, query) {
  text = text.toLowerCase();
  query = query.toLowerCase();
  const indices = [];
  let i = 0;
  for (let j = 0; j < query.length; j++) {
    const at = text.indexOf(query[j], i);
    if (at === -1) return null;
    indices.push(at);
    i = at + 1;
  }
  return indices;
}

// ─── The panel ────────────────────────────────────────────────────────────

export class ThemePanel {
  constructor({ onApply, refreshView, notify } = {}) {
    this.onApply = onApply;
    // Placeholder injection changes the layout, so entering, moving and
    // leaving label-edit mode must all redraw.
    this.refreshView = refreshView ?? (() => {});

    this.root = document.getElementById('theme-panel');
    this.filter = document.getElementById('theme-filter');
    this.filterStrip = document.getElementById('filter-strip');
    this.tree = document.getElementById('theme-tree');

    const { sections, byPath, legendFields } = buildSchema();
    this.sections = sections;
    this.byPath = byPath;
    this.legendFields = legendFields;

    this.theme = null;
    // The document's label text (title, axis titles, legend titles, …),
    // loaded alongside the theme and covered by the same undo history.
    this.labels = null;
    this.applyTimer = null;
    this.lastApply = 0;
    // The last apply handed to Rust, still in flight or settled — what a
    // flush waits on.
    this.applyFlight = null;
    // The state (stateJson) Rust holds for the loaded scope: the last
    // load's answer or the last apply sent. A save writes this, not the
    // in-memory state, which can be ahead of it by a throttled edit.
    this.appliedJson = null;
    // Load bookkeeping: each load takes the next id, and only the newest
    // may install its answer; `loadedScope` names the scope whose data
    // `theme` / `labels` / the undo stacks hold.
    this.loadId = 0;
    this.loadedScope = null;
    // The scope a setScope still flushing towards, if any.
    this.requestedScope = null;
    // Expanded paths survive re-renders (filtering, an edit) so the tree
    // doesn't collapse under the user's cursor.
    this.open = new Set();
    // Bodies stashed when an element is blanked, so un-blanking restores
    // them: `${scope}:${json}` → the element's pre-Blank JSON value.
    this.blanked = new Map();
    // The color picker: which chip's color it edits (its data-color-key)
    // plus the drill-in trail for nested colors (a mix's endpoint, an
    // alpha's base — each { label, lens } a step into the root value).
    // The element lives outside the tree so an edit's re-render doesn't
    // destroy it; commits re-read the fresh chip after each render.
    this.picker = null;
    this.pickerEl = null;

    // Undo/redo history: whole-theme snapshots taken before each edit. The
    // theme is a few KB of JSON, so snapshots beat a patch protocol.
    this.undoStack = [];
    this.redoStack = [];
    // The theme as last loaded or saved — what the dirty star compares
    // against, so undoing back to it clears the star.
    this.savedJson = null;

    // Scope: 'document' edits the document theme; anything else is a patch
    // id and edits that patch's ThemePart override layer. In patch scope
    // `this.theme` is the (sparse) override and `this.documentTheme` the
    // layer it inherits from; in document scope the two are the same JSON.
    this.scope = 'document';
    this.documentTheme = null;
    // The document's scope tree (patches and nested compositions), for the
    // switcher.
    this.scopes = [];
    // Undo state of scopes not currently shown, so switching scope neither
    // loses a history nor tangles two scopes' edits into one stack.
    // scope → { undo, redo, savedJson, lastJson }.
    this.histories = new Map();

    this.scopeSelect = document.getElementById('theme-scope');
    this.scopeSelect.addEventListener('change', () => this.setScope(this.scopeSelect.value));
    this.highlight = document.getElementById('scope-highlight');

    // The themes bar: a base picked from the complete themes (the
    // built-ins and the theme-kind registry entries) and, below it,
    // the theme parts layered over the base — added from the part-kind
    // entries, removed individually. Applying anything there swaps the
    // whole theme at once, so it works outside the tree's undo
    // history — see afterRegistryChange.
    this.notify = notify ?? { warn: () => {}, toast: () => {} };
    this.themesBar = document.getElementById('themes-bar');
    this.themeHeading = document.getElementById('theme-heading');
    this.themesPicker = document.getElementById('themes-picker');
    this.themesBase = document.getElementById('themes-base');
    this.themesExport = document.getElementById('themes-export');
    this.partsStack = document.getElementById('parts-stack');
    this.partsAdd = document.getElementById('parts-add');
    // `{base, parts, can_diff}` as `theme_info` last answered.
    this.themeInfo = null;
    // The bars' open dropdown and which button owns it ('picker' |
    // 'parts' | 'export'), so another button re-aims it rather than
    // closing.
    this.themesMenu = null;
    this.themesMenuKind = null;
    this.themesPicker.addEventListener('click', () => this.toggleThemesMenu('picker'));
    this.themesExport.addEventListener('click', () => this.toggleThemesMenu('export'));
    this.partsAdd.addEventListener('click', () => this.toggleThemesMenu('parts'));

    // The YAML view: the adjustments layer edited as a theme-part
    // document rather than through the tree. `yamlCm` is the
    // CodeMirror EditorView once built; `yamlApplying` marks the
    // load() an apply of our own triggered, which must not re-seed the
    // editor out from under the cursor; `yamlPending` is an edit that
    // landed mid-apply and owes another one.
    this.yamlToggle = document.getElementById('yaml-toggle');
    this.yamlView = document.getElementById('yaml-view');
    this.yamlError = document.getElementById('yaml-error');
    this.yamlEditorEl = document.getElementById('yaml-editor');
    this.yamlMode = false;
    this.yamlCm = null;
    this.yamlKit = null;
    this.yamlTimer = null;
    this.yamlApplying = false;
    this.yamlPending = false;
    // The applyYaml in flight, so a flush can wait for it.
    this.yamlFlight = null;
    // The resolved CodeMirror module (yamlModule caches the import
    // promise) and whether showYamlError left a mark in the text.
    this.kit = null;
    this.yamlMarked = false;
    this.yamlToggle.addEventListener('click', () => this.setYamlMode(!this.yamlMode));

    // The export metadata sheet: name / description / version, written
    // into the YAML as inert keys. `metaMode` is the export mode the
    // open sheet is collecting for.
    this.metaDialog = document.getElementById('theme-meta-dialog');
    this.metaForm = document.getElementById('theme-meta-form');
    this.metaName = document.getElementById('theme-meta-name');
    this.metaDesc = document.getElementById('theme-meta-desc');
    this.metaVersion = document.getElementById('theme-meta-version');
    this.metaMode = null;
    this.metaForm.addEventListener('submit', (event) => {
      event.preventDefault();
      this.metaDialog.close();
      this.exportTheme(this.metaMode);
    });
    document
      .getElementById('theme-meta-cancel')
      .addEventListener('click', () => this.metaDialog.close());

    // The two editors share the one sidebar, switched by the tabs up top;
    // the visible tab *is* the mode. The Labels tab turns label-edit mode
    // on: the canvas carries the click-to-edit outlines and the active
    // scope's placeholders, and the tab holds the formatting controls for
    // the label being edited.
    this.labelLayer = document.getElementById('label-layer');
    this.mode = 'theme';
    this.tabTheme = document.getElementById('tab-theme');
    this.tabLabels = document.getElementById('tab-labels');
    this.labelsView = document.getElementById('labels-view');
    this.tabTheme.addEventListener('click', () => this.setMode('theme'));
    this.tabLabels.addEventListener('click', () => this.setMode('labels'));
    // The slot whose editor is open.
    this.editingSlot = null;
    // The open in-render editing session: `{ slot }` while Rust holds
    // the text, selection and caret. Null when no label is being
    // edited.
    this.session = null;
    this.formatBar = document.getElementById('format-bar');
    this.labelInput = document.getElementById('label-input');
    // Promises waiting for the next drawn frame, resolved by
    // refreshLabelSlots — the session's markdown-enable retry needs to
    // know when a fresh frame (and its retained layout) has landed.
    this.frameWaiters = [];
    this.wireLabelInput();
    for (const button of this.formatBar.querySelectorAll('button[data-format]')) {
      // Keep focus on the hidden input: a button that takes focus would
      // blur-commit the session mid-format.
      button.addEventListener('mousedown', (event) => event.preventDefault());
      button.addEventListener('click', () => {
        this.sessionOp({ kind: 'format', format: button.dataset.format });
      });
    }
    for (const button of this.formatBar.querySelectorAll('button[data-block]')) {
      button.addEventListener('mousedown', (event) => event.preventDefault());
      button.addEventListener('click', () => {
        this.sessionOp({ kind: 'format', format: JSON.parse(button.dataset.block) });
      });
    }
    // Text colour: one "A" in the typography group, tinted with the
    // selection's colour (the UI accent stands in for "auto"). Pressing
    // it with no colour active opens the theme editor's colour picker
    // on it — WKWebView has no native picker for input[type=color] —
    // and pressing it while coloured clears back to auto. The A is the
    // chip: syncFormatBar keeps its _ctl current with the caret.
    this.colorToggle = this.formatBar.querySelector('#color-toggle');
    this.colorToggle.dataset.colorKey = 'label-color';
    this.colorToggle.addEventListener('mousedown', (event) => event.preventDefault());
    this.colorToggle.addEventListener('click', () => {
      if (this.lastLabelState?.color_value) {
        if (this.picker?.key === 'label-color') this.closePicker();
        this.sessionOp({ kind: 'format', format: 'clear_color' });
        this.labelInput.focus();
      } else if (this.picker?.key === 'label-color') {
        this.closePicker();
      } else {
        this.openPicker(this.colorToggle);
      }
    });
    // A press that begins anywhere in the bar is never a click-away for
    // the session's blur handler: WebKit's stepper takes the field's
    // focus without making it the active element, so a spinner click
    // would otherwise read as focus leaving the bar and end the
    // session, selection included.
    this.barPointerDown = false;
    // True while the insert-image file dialog is up: its focus grab is
    // not a click-away, so the blur handler leaves the session alone.
    this.fileDialogOpen = false;
    this.formatBar.addEventListener('mousedown', () => {
      this.barPointerDown = true;
    });
    document.addEventListener('mouseup', () => {
      this.barPointerDown = false;
    });
    const sizePicker = this.formatBar.querySelector('input[data-style="size"]');
    this.sizePicker = sizePicker;
    // The list's "—" (or "auto", or an emptied field) clears back to
    // the inherited size; anything else must parse to a positive point
    // size. The field is rewritten from the answered state, which also
    // reverts an unparseable entry.
    sizePicker.addEventListener('change', () => {
      const raw = sizePicker.value.trim().toLowerCase();
      const size = parseFloat(raw);
      if (raw === '' || raw === '—' || raw === 'auto') {
        this.sessionOp({ kind: 'format', format: 'clear_size' });
      } else if (Number.isFinite(size) && size > 0) {
        this.sessionOp({ kind: 'format', format: { size } });
      }
      this.labelInput.focus();
    });
    // Heading as a dropdown button in the block group: the button
    // wears the caret's level, the menu lists the six, and picking the
    // worn level toggles it off (block formats toggle server-side).
    this.headingBtn = this.formatBar.querySelector('#block-heading-btn');
    this.headingMenu = this.formatBar.querySelector('#heading-menu');
    this.headingBtn.addEventListener('mousedown', (event) => event.preventDefault());
    this.headingBtn.addEventListener('click', () => {
      // The colour A's pattern: pressed while active toggles the worn
      // level off; pressed while inactive opens the level menu (and a
      // second press there closes it again).
      const current = this.lastLabelState?.block?.heading;
      if (current && this.headingMenu.hidden) {
        this.sessionOp({ kind: 'format', format: { heading: current } });
        this.labelInput.focus();
      } else if (this.headingMenu.hidden) {
        this.openBarMenu(this.headingMenu, this.headingBtn);
      } else {
        this.closeBarMenu();
      }
    });
    for (const item of this.headingMenu.querySelectorAll('button[data-level]')) {
      item.addEventListener('mousedown', (event) => event.preventDefault());
      item.addEventListener('click', () => {
        this.sessionOp({
          kind: 'format',
          format: { heading: parseInt(item.dataset.level, 10) },
        });
        this.closeBarMenu();
        this.labelInput.focus();
      });
    }
    // Insert link / image. The link button opens a menu asking for the
    // URL — the one bar control that takes real focus, safe because the
    // session's blur handler spares focus landing inside the bar. While
    // the caret sits in a link the button is active, and pressing it
    // removes the link instead — the toggle pattern the inline-format
    // buttons follow. The image button asks the host for a file with
    // the system dialog and inserts what it picks; a cancelled dialog
    // inserts nothing.
    this.linkBtn = this.formatBar.querySelector('#insert-link-btn');
    this.linkMenu = this.formatBar.querySelector('#link-menu');
    this.linkUrl = this.linkMenu.querySelector('#link-url');
    this.linkBtn.addEventListener('mousedown', (event) => event.preventDefault());
    this.linkBtn.addEventListener('click', () => {
      if (this.lastLabelState?.link) {
        this.sessionOp({ kind: 'remove_link' });
        this.closeBarMenu();
        this.labelInput.focus();
        return;
      }
      if (this.linkMenu.hidden) {
        this.openBarMenu(this.linkMenu, this.linkBtn);
        this.linkUrl.value = '';
        this.linkUrl.focus();
      } else {
        this.closeBarMenu();
      }
    });
    const insertLink = () => {
      const dest = this.linkUrl.value.trim();
      const refused = linkRefusal(dest);
      if (refused) {
        // The menu stays open on the rejected text, so it can be fixed.
        this.notify.warn(refused);
        this.linkUrl.focus();
        this.linkUrl.select();
        return;
      }
      if (dest) this.sessionOp({ kind: 'insert_link', dest });
      this.closeBarMenu();
      this.labelInput.focus();
    };
    this.linkMenu.querySelector('#link-insert').addEventListener('click', insertLink);
    this.linkUrl.addEventListener('keydown', (event) => {
      if (event.key === 'Enter') {
        event.preventDefault();
        insertLink();
      } else if (event.key === 'Escape') {
        this.closeBarMenu();
        this.labelInput.focus();
      }
    });
    const imageBtn = this.formatBar.querySelector('#insert-image-btn');
    imageBtn.addEventListener('mousedown', (event) => event.preventDefault());
    imageBtn.addEventListener('click', async () => {
      // The file dialog takes the window's focus, which blurs the
      // session's input — the flag tells the blur handler this is the
      // bar's own doing, not a click-away.
      this.fileDialogOpen = true;
      try {
        const dest = await invoke('pick_image');
        if (dest) this.sessionOp({ kind: 'insert_image', dest });
      } finally {
        this.fileDialogOpen = false;
      }
      this.labelInput.focus();
    });
    // Custom style-sheet classes as a collapsible section: every
    // class the sheet defines, each with an independent span and
    // block toggle. Unlike the single-value controls above classes
    // stack, so worn state stays visible here rather than behind a
    // dropdown.
    this.classSection = this.formatBar.querySelector('#class-section');
    this.classList = this.formatBar.querySelector('#class-list');
    this.classSectionToggle = this.formatBar.querySelector('#class-section-toggle');
    this.classListOpen = false;
    // A manual collapse wins over the auto-expansion a worn class
    // would otherwise trigger.
    this.classListTouched = false;
    // The (names + summaries) key the rows were built from — the
    // theme tab can add classes between syncs.
    this.classRowsKey = null;
    // The whole header row toggles, as the theme tree's does.
    this.classSectionToggle.addEventListener('click', () => {
      this.classListOpen = !this.classListOpen;
      this.classListTouched = true;
      this.syncClassSection();
    });
    // Which label the bar is styling, and the list of slots to pick one.
    this.editingIndicator = document.getElementById('labels-editing');
    this.labelsList = document.getElementById('labels-list');
    this.setBarEnabled(false);
    document.addEventListener('keydown', (event) => {
      if (!this.labelEdit || event.key !== 'Escape') return;
      // An open session's Escape is the input's (it commits instead);
      // focus off the input — say, on a format-bar control — would let
      // one bubble here, so check rather than rely on propagation.
      if (this.session) return;
      this.setMode('theme');
      event.stopPropagation();
    });

    // Debounced: a render rebuilds every editor in the tree, which per
    // keystroke makes typing a query lag behind the fingers.
    this.filterTimer = null;
    this.filter.addEventListener('input', () => {
      clearTimeout(this.filterTimer);
      this.filterTimer = setTimeout(() => {
        this.filterTimer = null;
        this.render();
      }, FILTER_MS);
    });

    // A render deferred while an editor had focus (see render()) lands once
    // focus leaves the tree. The timeout lets focus settle on its next
    // target before checking, since focusout fires before focusin.
    this.renderPending = false;
    this.tree.addEventListener('focusout', () => {
      if (!this.renderPending) return;
      setTimeout(() => {
        if (this.renderPending && !this.tree.contains(document.activeElement)) {
          this.renderPending = false;
          this.render();
        }
      });
    });
    // The picker's counterpart: an edit made while a text field inside
    // the picker had focus left its rebuild owed (see refreshPickerAfterEdit).
    this.pickerPending = false;
    this.root.addEventListener('focusout', () => {
      if (!this.pickerPending) return;
      setTimeout(() => {
        if (this.pickerPending && !this.pickerEl?.contains(document.activeElement)) {
          this.pickerPending = false;
          this.refreshPicker();
        }
      });
    });

    // The picker closes on a press anywhere outside it — except on a color
    // chip, whose own click handler opens or switches the picker.
    document.addEventListener('mousedown', (event) => {
      if (!this.picker) return;
      if (this.pickerEl?.contains(event.target)) return;
      if (event.target.closest?.('[data-color-key]')) return;
      this.closePicker();
    });
    document.addEventListener('keydown', (event) => {
      if (event.key !== 'Escape') return;
      if (this.picker || this.themesMenu) {
        this.closePicker();
        this.closeThemesMenu();
        event.stopPropagation();
      }
    });

    // The picker is placed against its chip: follow the chip when the
    // tree scrolls (positionPicker closes it once the chip leaves the
    // visible band).
    this.tree.addEventListener('scroll', () => {
      if (this.picker) this.positionPicker();
    });
  }

  get visible() {
    return !this.root.hidden;
  }

  /** Label-edit mode is the Labels tab showing. */
  get labelEdit() {
    return this.visible && this.mode === 'labels';
  }

  /** The menu items are per-editor toggles (View ▸ Theme Editor ⌘J, View ▸
   *  Label Editor ⌘L): asking for the editor already showing closes the
   *  panel, anything else opens it on that tab. */
  toggleMode(mode) {
    if (this.visible && this.mode === mode) {
      this.close();
      return;
    }
    this.show();
    this.setMode(mode);
  }

  show() {
    this.root.hidden = false;
    if (this.theme === null) this.load();
  }

  close() {
    this.setMode('theme');
    this.root.hidden = true;
  }

  /** Fetch the current scope's theme layer and labels. Called on
   *  show/reload and by `setScope`. `fresh` marks a different document
   *  entirely: scope and every stashed history belong to the old one.
   *  Answers whether this load's result was installed — false when the
   *  scope changed or a newer load started while it was in flight, in
   *  which case it touched nothing. */
  async load({ fresh = false } = {}) {
    // The picker's chip belongs to the pre-load tree.
    this.closePicker();
    // A pending apply or YAML apply holds edits to the state being
    // replaced; firing after the load it would write them over whatever
    // the load installs, or into another scope. Callers that must not
    // lose one flush first. The exception is the load that follows our
    // own YAML apply, under which a fresh keystroke's timer is live.
    if (!this.yamlApplying) this.cancelPendingApplies();
    if (fresh) {
      this.scope = 'document';
      this.requestedScope = null;
      this.histories.clear();
      this.blanked.clear();
    }
    const id = ++this.loadId;
    const entryScope = this.scope;
    // The baseline survives a reload of the scope already shown: the
    // file did not change, so neither did what the state compares to.
    const keepBaseline =
      !fresh && this.theme !== null && this.loadedScope === entryScope && this.savedJson !== null;
    const scope = this.scopeParam();
    let payload = null;
    try {
      const [scopes, themePayload, labels] = await Promise.all([
        invoke('list_scopes'),
        invoke('get_theme', { scope }),
        invoke('get_labels', { scope }),
      ]);
      payload = { scopes, themePayload, labels };
    } catch {
      // No document — the panel stays empty.
    }
    // Superseded: a newer load (or a scope switch, or clear()) owns the
    // panel now, and this answer may describe another scope.
    if (id !== this.loadId || this.scope !== entryScope) return false;
    if (payload) {
      const { scopes, themePayload, labels } = payload;
      this.scopes = scopes;
      this.documentTheme = themePayload.document;
      // Patch scope edits the override layer; an absent override is an
      // empty (sparse) object, materialized per edit.
      this.theme =
        this.scope === 'document'
          ? themePayload.document
          : this.fromPart(themePayload.override ?? {});
      this.labels = labels;
    } else {
      this.theme = null;
      this.documentTheme = null;
      this.labels = null;
    }
    this.loadedScope = this.theme === null ? null : this.scope;
    // A load is a fresh history: nothing here can be undone. The dirty
    // star compares against the on-disk state — this one, unless the
    // scope was already loaded and its baseline is still the file's.
    this.undoStack = [];
    this.redoStack = [];
    this.appliedJson = this.theme === null ? null : this.stateJson();
    if (!keepBaseline || this.theme === null) this.savedJson = this.appliedJson;
    this.renderScopeSwitcher();
    this.render();
    this.updateHighlight();
    this.refreshThemesBar();
    // The YAML editor is a projection of the theme: any load that
    // isn't the follow-up to our own apply re-derives it. Our own
    // apply's load must not — that would move the user's cursor.
    if (this.yamlMode && !this.yamlApplying) await this.seedYaml();
    return true;
  }

  clear() {
    this.closePicker();
    this.closeThemesMenu();
    this.cancelPendingApplies();
    // An in-flight load must not repopulate the emptied panel.
    this.loadId++;
    this.loadedScope = null;
    this.requestedScope = null;
    this.appliedJson = null;
    if (this.yamlCm) {
      this.yamlCm.destroy();
      this.yamlCm = null;
    }
    this.yamlMode = false;
    this.yamlMarked = false;
    this.yamlView.hidden = true;
    this.filter.hidden = false;
    this.yamlToggle.setAttribute('aria-pressed', 'false');
    this.themeInfo = null;
    this.theme = null;
    this.documentTheme = null;
    this.labels = null;
    this.scopes = [];
    this.scope = 'document';
    this.histories.clear();
    this.blanked.clear();
    this.undoStack = [];
    this.redoStack = [];
    this.savedJson = null;
    this.highlight.hidden = true;
    this.setMode('theme');
    this.render();
  }

  /** The scope parameter the Rust commands take: null for the document. */
  scopeParam() {
    return this.scope === 'document' ? null : this.scope;
  }

  /** The vendored CodeMirror bundle, imported on first use so the
   *  tree never pays for it. */
  async yamlModule() {
    this.yamlKit ??= import('./vendor/codemirror-yaml.js');
    return this.yamlKit;
  }

  /** Swap the tree for a YAML editor over the same adjustments layer
   *  (and back). Entering re-derives the document from the theme;
   *  leaving flushes any debounced edit and reloads the tree, so the
   *  two never hold state at once. */
  async setYamlMode(on) {
    if (on === this.yamlMode) return;
    if (on) {
      if (this.theme === null) await this.load();
      if (this.theme === null) return;
      // The editor seeds from Rust: a tree edit still in the throttle
      // would be missing from it, and the first YAML apply would undo it.
      await this.flush();
      this.yamlMode = true;
      this.filter.hidden = true;
      this.tree.hidden = true;
      this.yamlView.hidden = false;
      this.yamlToggle.setAttribute('aria-pressed', 'true');
      await this.seedYaml();
    } else {
      this.yamlMode = false;
      this.yamlToggle.setAttribute('aria-pressed', 'false');
      // A debounced or in-flight apply lands before the reload below,
      // which would otherwise cancel it.
      await this.flush();
      this.yamlView.hidden = true;
      this.filter.hidden = false;
      this.tree.hidden = false;
      await this.load();
    }
  }

  /** Fetch the scope's adjustments as YAML and (re)build the editor
   *  with them. Called on entering the mode and whenever the theme
   *  changes hands elsewhere — a scope switch, a reload — since the
   *  editor is a projection of the theme, not a store of it. */
  async seedYaml() {
    let yaml;
    try {
      yaml = await invoke('get_adjustments_yaml', { scope: this.scopeParam() });
    } catch {
      return; // No document — the editor stays empty.
    }
    // An empty layer arrives as the api_version header alone, which
    // is also the right starting point for hand-authoring. The
    // fallback should never fire — it guards a broken command, not an
    // empty layer.
    if (yaml.trim() === '') {
      yaml = 'api_version: theme/1.0\n';
    }
    const kit = (this.kit = await this.yamlModule());
    // Schema-driven linting / completion / hover; [] when the schema
    // can't be had, leaving the editor exactly as capable as before.
    const assist = await schemaExtensions(kit, (message) => this.notify.warn(message));
    // The dark theme is picked as the editor is built; a system
    // appearance change takes effect on the next open.
    const dark = matchMedia('(prefers-color-scheme: dark)').matches;
    const state = kit.EditorState.create({
      doc: yaml,
      extensions: [
        // The assist precedes basicSetup deliberately: basicSetup's
        // completion keymap is itself Prec.highest, and keymaps of
        // equal precedence are won by the earlier extension — the
        // assist's Enter binding only beats accept-on-Enter from
        // here.
        assist,
        kit.basicSetup,
        kit.yaml(),
        dark ? kit.oneDark : [],
        kit.EditorView.updateListener.of((update) => {
          if (update.docChanged) this.scheduleYamlApply();
        }),
      ],
    });
    if (this.yamlCm) this.yamlCm.destroy();
    this.yamlCm = new kit.EditorView({ state, parent: this.yamlEditorEl });
    this.showYamlError(null);
  }

  /** Debounce applying what the editor holds; 400 ms is long enough
   *  to type a value without re-rendering under each keystroke. */
  scheduleYamlApply() {
    if (this.yamlTimer) clearTimeout(this.yamlTimer);
    this.yamlTimer = setTimeout(() => {
      this.yamlTimer = null;
      this.applyYaml();
    }, 400);
  }

  /** Install the editor's document as the scope's adjustments layer.
   *  One flight at a time: an edit that lands mid-apply reschedules
   *  itself rather than racing. A successful apply reloads the tree's
   *  model — the fold retires any applied parts — and invalidates the
   *  saved baseline, as afterRegistryChange does. Answers the flight,
   *  which a flush awaits. */
  applyYaml() {
    if (!this.yamlCm) return Promise.resolve();
    if (this.yamlApplying) {
      this.yamlPending = true;
      return this.yamlFlight ?? Promise.resolve();
    }
    this.yamlApplying = true;
    this.yamlFlight = this.runYamlApply().finally(() => {
      this.yamlFlight = null;
    });
    return this.yamlFlight;
  }

  /** The body of one applyYaml flight. */
  async runYamlApply() {
    const scope = this.scope;
    try {
      await invoke('apply_adjustments_yaml', {
        scope: this.scopeParam(),
        yaml: this.yamlCm.state.doc.toString(),
      });
      this.showYamlError(null);
      // The panel moved on to another scope or document mid-flight; its
      // own load describes what is showing.
      if (this.scope !== scope) return;
      // Invalidated after the load, which keeps the baseline it found.
      if (await this.load()) this.savedJson = '';
      this.refreshThemesBar();
      this.refreshView();
    } catch (error) {
      this.showYamlError(error);
    } finally {
      this.yamlApplying = false;
      if (this.yamlPending) {
        this.yamlPending = false;
        this.scheduleYamlApply();
      }
    }
  }

  /** Show an apply failure in the banner below the editor, and mark
   *  its location in the text when the parser gave one; a null error
   *  clears both. The mark is a forced diagnostic, so the schema
   *  linter's next pass replaces it — editing to fix the problem
   *  clears the mark, which is the right lifecycle for it. Clearing
   *  happens only when a mark was set: writing empty diagnostics on
   *  every successful apply cleared the gutter under the linter,
   *  flickering it on each keystroke. */
  showYamlError(error) {
    const clear = error === null || error === undefined;
    this.yamlError.hidden = clear;
    const kit = this.kit;
    const view = this.yamlCm;
    if (clear) {
      if (this.yamlMarked && kit && view) {
        view.dispatch(kit.setDiagnostics(view.state, []));
        this.yamlMarked = false;
      }
      return;
    }
    const message = error.message ?? String(error);
    this.yamlError.textContent = message;
    if (!kit || !view) return;
    if (!Number.isInteger(error.line) || !Number.isInteger(error.column)) return;
    // serde_yaml's 1-based line/column, clamped into the document: a
    // parse failure can point one past the last line or column.
    const doc = view.state.doc;
    const line = doc.line(Math.min(Math.max(error.line, 1), doc.lines));
    const from = Math.min(line.from + error.column - 1, line.to);
    view.dispatch(
      kit.setDiagnostics(view.state, [{ from, to: from, severity: 'error', message }]),
    );
    this.yamlMarked = true;
  }

  /** Switch which layer the tree edits, preserving each scope's undo
   *  history across the switch. */
  async setScope(scope) {
    if (this.theme === null || scope === (this.requestedScope ?? this.scope)) return;
    // Recorded before the flush below yields, so a second switch made
    // meanwhile supersedes this one rather than being dropped as a no-op.
    this.requestedScope = scope;
    // Pending edits belong to the scope they were made in: land them
    // there before scopeParam() names another.
    await this.flush();
    if (this.requestedScope !== scope) return;
    this.requestedScope = null;
    if (scope === this.scope || this.theme === null) return;
    // Stashed under the scope the stacks describe, which is not
    // this.scope while an earlier switch's load is still in flight.
    if (this.loadedScope !== null) {
      this.histories.set(this.loadedScope, {
        undo: this.undoStack,
        redo: this.redoStack,
        savedJson: this.savedJson,
        lastJson: this.stateJson(),
      });
    }
    this.scope = scope;
    // Superseded by a later switch: that one restores its own history.
    if (!(await this.load())) return;
    const stashed = this.histories.get(scope);
    if (stashed) {
      this.undoStack = stashed.undo;
      this.redoStack = stashed.redo;
      this.savedJson = stashed.savedJson;
      // The live fields carry this scope now; a stale copy left behind
      // would keep answering isDirty with the state as it was left.
      this.histories.delete(scope);
    }
    this.render();
    // The list's empty slots belong to the scope.
    if (this.labelEdit) await this.refreshLabelSlots();
  }

  /** Rebuild the scope switcher's options from the loaded scope tree.
   *  Hidden when the document is a single flat patch — then the document
   *  scope is the only meaningful one. */
  renderScopeSwitcher() {
    const sel = this.scopeSelect;
    sel.textContent = '';
    // One patch and no nesting: the switcher would offer a choice between
    // two names for the same thing.
    sel.hidden = this.scopes.length <= 1;
    const doc = el('option', '', 'Document');
    doc.value = 'document';
    sel.appendChild(doc);
    for (const entry of this.scopes) {
      // Non-breaking spaces: an <option>'s leading ASCII whitespace is
      // collapsed away, which would flatten the tree. Everything indents
      // one level under "Document", then one per nesting depth.
      const indent = '\u00A0\u00A0'.repeat(entry.depth + 1);
      // A textual icon for the entry's nature: ⧉ a composition,
      // ∿ a plot, ▤ a table, ▢ an empty patch.
      const icon =
        entry.kind === 'Composition'
          ? '⧉'
          : entry.has_table
            ? '▤'
            : entry.plot_count > 0
              ? '∿'
              : '▢';
      const label =
        entry.kind === 'Patch'
          ? `${indent}${icon} ${entry.label}${entry.label === entry.id ? '' : ` (${entry.id})`}`
          : `${indent}${icon} ${entry.label}`;
      const opt = el('option', '', label);
      opt.value = entry.id;
      sel.appendChild(opt);
    }
    // The current scope is a valid selection whenever it names any
    // entry — a composition as much as a patch.
    sel.value = this.scopes.some((entry) => entry.id === this.scope) ? this.scope : 'document';
  }

  /** Dim everything outside the scoped patch, or hide the dimming when the
   *  document scope is up. Geometry comes from Rust's last layout, so the
   *  hole is re-queried on every frame (see app.js's onFrame). */
  async updateHighlight() {
    const scope = this.scope;
    if (!this.visible || scope === 'document' || this.theme === null) {
      this.highlight.hidden = true;
      return;
    }
    let rect = null;
    try {
      rect = await invoke('scope_rect', { id: scope });
    } catch {
      // No document, or no frame yet — the box simply stays hidden.
    }
    // The answer is stale if the user switched scope while it was in flight.
    if (this.scope !== scope) return;
    // A null answer is a frame in flight — an edit (or a session's
    // write-through) dropped the pick index and the replacement frame
    // has not landed — not an absent patch. Keep the last geometry:
    // hiding here blinks the dim off and back on every keystroke.
    if (!rect) return;
    const canvas = document.getElementById('plot');
    const x = canvas.offsetLeft + rect[0];
    const y = canvas.offsetTop + rect[1];
    const right = x + rect[2];
    const bottom = y + rect[3];
    const [top, bot, left, rig] = this.highlight.children;
    top.style.cssText = `left:0; top:0; right:0; height:${Math.max(0, y)}px`;
    bot.style.cssText = `left:0; top:${bottom}px; right:0; bottom:0`;
    left.style.cssText = `left:0; top:${y}px; width:${Math.max(0, x)}px; height:${rect[3]}px`;
    rig.style.cssText = `left:${right}px; top:${y}px; right:0; height:${rect[3]}px`;
    this.highlight.hidden = false;
  }

  /** Theme and labels together — the unit undo, redo and the dirty star
   *  all speak in. */
  snapshot() {
    return { theme: this.theme, labels: this.labels };
  }

  // ─── Label-edit mode ──────────────────────────────────────────────────
  //
  // The label editor (View ▸ Label Editor, ⌘L) is chrome on the canvas,
  // not a panel: every existing label gets a clickable outline, and the
  // sidebar lists every slot of the *active* scope — empty ones included,
  // which draw nothing and are reachable from the list alone. Scope
  // follows the click — clicking another patch's label (or bare panel,
  // via app.js's canvas click) activates that scope first, so overlapping
  // composition- and patch-level slots never compete on screen.

  /** Switch which editor the sidebar shows. Entering the Labels tab turns
   *  label-edit mode on: the overlay marks the drawn labels and the list
   *  fills. Leaving the tab commits any open session. */
  async setMode(mode) {
    if (mode === this.mode) return;
    if (mode === 'labels' && this.theme === null) {
      // The sidebar may never have been opened; label editing needs the
      // same theme and labels model its edits write through.
      await this.load();
      if (this.theme === null) return;
    }
    if (mode === 'theme' && this.session) await this.endLabelSession(true);
    if (mode === 'labels' && this.yamlMode) await this.setYamlMode(false);
    this.mode = mode;
    const labels = mode === 'labels';
    this.tabTheme.setAttribute('aria-selected', String(!labels));
    this.tabLabels.setAttribute('aria-selected', String(labels));
    this.filterStrip.hidden = labels;
    this.themesBar.hidden = labels;
    this.themeHeading.hidden = labels;
    this.partsStack.hidden = labels;
    this.tree.hidden = labels;
    this.labelsView.hidden = !labels;
    this.editingSlot = null;
    this.labelLayer.textContent = '';
    this.labelLayer.hidden = !labels;
    await this.refreshLabelSlots();
  }

  /** Re-fetch slot geometry against the frame on screen and redraw the
   *  overlay and the list. Called on every frame (app.js's onFrame) —
   *  geometry moves when the layout does. No-op outside label-edit
   *  mode. */
  async refreshLabelSlots() {
    const waiters = this.frameWaiters.splice(0);
    for (const resolve of waiters) resolve();
    if (!this.labelEdit || this.theme === null) return;
    // A frame arriving mid-session doesn't rebuild the overlay: the boxes
    // under the cursor (and the editing slot's bare look) are kept as the
    // session opened them — openLabelSession does that one rebuild.
    if (this.editingSlot) return;
    let slots = null;
    try {
      slots = await invoke('label_slots', { scope: this.scopeParam() });
    } catch {
      // No document — the layer simply stays empty.
    }
    // A stale answer (mode or scope changed while the query was in
    // flight) is dropped. So is a null one: it means the frame's pick
    // index was just dropped by an edit and the replacement frame has
    // not landed — rendering that as "no slots" would empty the list
    // and the overlay until some unrelated redraw re-asked.
    if (!this.labelEdit || !slots) return;
    this.renderLabelSlots(slots);
  }

  /** Draw the overlay boxes: click targets over every drawn label. Empty
   *  slots carry no rect — they draw nothing, so the list is their only
   *  handle. The slot a session is open on wears the bare `editing`
   *  look — no veil, no border — so only Rust's painted caret and
   *  selection mark it. */
  renderLabelSlots(slots) {
    this.labelLayer.textContent = '';
    this.renderLabelsList(slots);
    const canvas = document.getElementById('plot');
    const ox = canvas.offsetLeft;
    const oy = canvas.offsetTop;
    // The box breathes a little past the text's own bounds: a frame
    // sitting tight against the ink reads as an outline of the label
    // rather than a target around it. Horizontal padding is twice the
    // vertical — a label's own leading already loosens it top and
    // bottom.
    const padX = 4;
    const padY = 2;
    const place = (box, rect) => {
      box.style.left = `${ox + rect[0] - padX}px`;
      box.style.top = `${oy + rect[1] - padY}px`;
      box.style.width = `${Math.max(rect[2] + 2 * padX, 14)}px`;
      box.style.height = `${Math.max(rect[3] + 2 * padY, 14)}px`;
    };
    for (const slot of slots.labels) {
      if (!slot.rect) continue;
      const editing = this.session && sameField(this.session.slot, slot);
      const box = el('div', `label-slot${editing ? ' editing' : ''}`);
      place(box, slot.rect);
      box.title = slot.plain ?? slot.text ?? '';
      box.addEventListener('mousedown', (event) => {
        event.preventDefault();
        event.stopPropagation();
        // Checked at event time: the overlay isn't rebuilt while a
        // session is open, so `editing` above is only paint.
        if (this.session && sameField(this.session.slot, slot)) {
          this.sessionPointer(event, slot);
        } else {
          this.openLabelSession(slot);
        }
      });
      this.labelLayer.appendChild(box);
    }
  }

  /** The sidebar's list of the *active* scope's slots: the keyboard-
   *  reachable way to pick a label, and the answer to "what can I
   *  edit here". The payload carries every scope's drawn labels — the
   *  overlay wants those, since clicking one switches scope — but the
   *  list is scoped, so a patch never reads as owning a neighbor's
   *  title. Placeholders read as the slot they'd fill. */
  renderLabelsList(slots) {
    this.labelsList.textContent = '';
    const active = this.scope === 'document' ? null : this.scope;
    for (const slot of slots.labels) {
      if ((slot.scope ?? null) !== active) continue;
      const item = el('button', 'label-item');
      item.type = 'button';
      item.setAttribute('role', 'listitem');
      const name = el('span', 'label-item-name', slotLabel(slot.field));
      const text = el(
        'span',
        'label-item-text',
        slot.placeholder ? 'Empty — click to add' : (slot.plain ?? slot.text ?? ''),
      );
      if (slot.placeholder) text.classList.add('placeholder');
      item.append(name, text);
      if (this.session && sameField(this.session.slot, slot)) {
        item.classList.add('editing');
        item.setAttribute('aria-current', 'true');
      }
      item.addEventListener('click', () => {
        if (this.session && sameField(this.session.slot, slot)) {
          this.labelInput.focus();
        } else {
          this.openLabelSession(slot);
        }
      });
      this.labelsList.appendChild(item);
    }
  }

  /** Mouse work inside the slot being edited: click places the caret,
   *  drag extends, double/triple-click selects the word / line. The
   *  coordinates are CSS px over the canvas, which is what the session
   *  speaks. */
  sessionPointer(event, slot) {
    const canvas = document.getElementById('plot');
    const rect = canvas.getBoundingClientRect();
    const point = { x: event.clientX - rect.left, y: event.clientY - rect.top };
    const mode = event.detail >= 3 ? 'line' : event.detail === 2 ? 'word' : 'char';
    this.sessionOp({ kind: 'select', ...point, mode, extend: event.shiftKey });
    if (mode !== 'char') return;
    // Drag-to-select: track until mouseup.
    const move = (e) => {
      this.sessionOp({
        kind: 'select',
        x: e.clientX - rect.left,
        y: e.clientY - rect.top,
        mode: 'char',
        extend: true,
      });
    };
    const up = () => {
      window.removeEventListener('mousemove', move);
      window.removeEventListener('mouseup', up);
    };
    window.addEventListener('mousemove', move);
    window.addEventListener('mouseup', up);
  }

  // ─── In-render editing session ──────────────────────────────────────
  //
  // Clicking a label opens a session on the render thread: Rust owns the
  // working text, the selection and the caret, paints them into the frame
  // itself, and writes every edit through to the document's labels. The
  // DOM's only part is the invisible #label-input, which exists so
  // keystrokes, dead keys, IME composition and paste have somewhere to
  // go, and the format bar along the top.

  /** A promise for the next drawn frame (its retained layouts are what
   *  a session binds to). */
  nextFrame() {
    return new Promise((resolve) => this.frameWaiters.push(resolve));
  }

  /** The theme-JSON location of the element that styles a slot — where
   *  `markdown: true` goes when a session formats a plain-text label. */
  slotThemePath(slot) {
    const [head, rest] = [slot.field[0], slot.field[1]];
    switch (head) {
      case 'title':
      case 'subtitle':
      case 'caption':
        // On a patch holding a table the free-text slots are the table's
        // cells, styled at table.<slot> rather than the plot's <slot>.
        if (slot.scope && this.labels?.tables?.length) return ['table', head];
        return [head];
      case 'axis': {
        const side = { bottom: [0, 0], top: [0, 1], left: [1, 0], right: [1, 1] }[rest];
        return side ? ['plot', 'axis', 'by_channel_side', side[0], side[1], 'title'] : null;
      }
      case 'legends':
        return ['plot', 'legend', 'title'];
      case 'tables': {
        // ["tables", index, key, …]: the free-text slots are TextElements
        // at table.<key>; the heading cells style through their heading
        // cascade layer.
        const key = slot.field[2];
        if (key === 'columns') return ['table', 'heading', 'column_label', 'text'];
        if (key === 'spanners') return ['table', 'heading', 'spanner', 'text'];
        if (key === 'stub_head') return ['table', 'heading', 'stub_head', 'text'];
        if (['title', 'subtitle', 'caption', 'footnote'].includes(key)) return ['table', key];
        return null;
      }
      default:
        return null;
    }
  }

  /** Set `markdown: true` on the slot's theme element (keeping any
   *  other overrides), apply, and wait for the frame that draws the
   *  label through the rich pipeline. */
  async ensureSlotMarkdown(slot) {
    const loc = this.slotThemePath(slot);
    if (!loc) return;
    const current = getAt(this.theme, loc);
    // A Set body carries every field the element's wire shape requires
    // (font is not optional): an Inherit element seeds from the empty
    // body, not from `{markdown: true}` alone.
    const next =
      current && typeof current === 'object' && 'Set' in current
        ? { Set: { ...current.Set, markdown: true } }
        : { Set: { ...emptyElement('text'), markdown: true } };
    this.edit(loc, next);
    this.applyNow();
    await this.nextFrame();
  }

  /** Open a session on a slot. An empty slot draws nothing of its own,
   *  so its element's markdown flag is set up front and Rust draws an
   *  invisible stand-in to reserve the band — the caret blinks there
   *  from the next frame on. A filled slot can fail its first begin
   *  when it still draws as plain text — no retained rich layout to
   *  bind to — in which case we flip its element's markdown flag and
   *  retry against the next frame. */
  async openLabelSession(slot) {
    if (this.session) await this.endLabelSession(true);
    this.editingSlot = slot;
    // Scope first: the markdown setup below writes to the scope's theme
    // layer, and reads the scope's labels to tell a table patch's slots
    // from a plot's.
    const scope = slot.scope ?? 'document';
    if (scope !== this.scope) await this.setScope(scope);
    if (slot.placeholder) await this.ensureSlotMarkdown(slot);
    const args = { scope: slot.scope ?? null, field: slot.field };
    let ok = await invoke('label_edit_begin', args).catch(() => false);
    if (!ok) {
      await this.ensureSlotMarkdown(slot);
      ok = await invoke('label_edit_begin', args).catch(() => false);
    }
    if (!ok) {
      this.editingSlot = null;
      return;
    }
    const session = { slot };
    this.session = session;
    this.setBarEnabled(true);
    this.setEditingLabel(slot);
    // Rebuild the overlay once so the editing slot takes the bare
    // `editing` look; frame refreshes skip the rebuild while the session
    // is open (see refreshLabelSlots).
    const slots = await invoke('label_slots', { scope: this.scopeParam() }).catch(() => null);
    // The session ended (or another replaced it) during the query: its
    // close already ran, and a blink started now would outlive it.
    if (this.session !== session) return;
    if (slots) this.renderLabelSlots(slots);
    // The caret blink lives on the frames: Rust reports the visible
    // phase per frame, so a steady refresh makes it pulse.
    clearInterval(this.blinkTimer);
    this.blinkTimer = setInterval(() => this.refreshView(), 560);
    this.labelInput.value = '';
    this.labelInput.focus();
    // A no-op preedit answers the initial state: the caret rect the
    // input should sit at and the style the bar should show.
    await this.sessionOp({ kind: 'preedit', text: '' });
  }

  /** Send one op to the session and reflect the answer: sidebar model,
   *  undo history, format-bar toggles, input placement, and a repaint
   *  (the frame is the editor's rendering). Only an op that changed the
   *  text is an edit — a caret move, a selection or an empty preedit
   *  leaves history, tree and dirty state alone. */
  async sessionOp(op) {
    const session = this.session;
    if (!session) return null;
    const loadId = this.loadId;
    let state;
    try {
      state = await invoke('label_edit_op', { op });
    } catch {
      state = null;
    }
    if (state === null) {
      // The session is gone (reload, failed write) — drop the UI too,
      // unless a newer session already replaced it.
      if (this.session === session) this.endLabelSessionUI();
      return null;
    }
    // Rust applied the op to the document, so its text is mirrored even
    // when the session closed meanwhile — skipping it would let the next
    // apply write the older text back. Not across a load, though: the
    // labels then describe whatever the load installed.
    const field = session.slot.field;
    const next = state.text === '' ? null : state.text;
    if (loadId === this.loadId && (getAt(this.labels, field) ?? null) !== next) {
      this.editLabel(field, next);
    }
    if (this.session !== session) return null;
    this.syncFormatBar(state);
    this.placeInput(state.cursor);
    this.refreshView();
    return state;
  }

  /** Commit (or with `commit: false` roll back) and close the session. */
  async endLabelSession(commit) {
    if (!this.session) return;
    try {
      await invoke('label_edit_end', { commit });
    } catch {
      // Already gone; the UI side closes regardless.
    }
    this.endLabelSessionUI();
    this.refreshView();
  }

  /** The DOM half of closing a session. The bar's controls freeze in
   *  their last state but disable: they belong to the session, and a
   *  click with none open would no-op silently. */
  endLabelSessionUI() {
    this.session = null;
    this.editingSlot = null;
    if (this.picker?.key === 'label-color') this.closePicker();
    clearInterval(this.blinkTimer);
    this.blinkTimer = null;
    this.labelInput.blur();
    this.setBarEnabled(false);
    this.setEditingLabel(null);
    // Restore the full overlay (the editing slot regains its outline) on
    // the next frame.
    if (this.labelEdit) this.refreshLabelSlots();
  }

  /** The label colour picker's commit: the spelling (a hex code or a
   *  CSS colour name — all a markdown colour span accepts) goes to the
   *  session as-is; `null` (the picker's "None") clears the span. */
  labelColorCommit(next) {
    if (next == null) {
      this.sessionOp({ kind: 'format', format: 'clear_color' });
    } else {
      this.sessionOp({ kind: 'format', format: { color: next } });
    }
  }

  /** The label colour picker's frame: the theme palette as a swatch
   *  grid (the theme picker's own look, committing `{@name …}`
   *  spellings), then the system colour well and the CSS colour names
   *  as a dropdown — the three spellings a markdown colour span
   *  accepts, not the theme picker's blends and pairs. */
  labelColorPickerBody(box, value, nullable) {
    const commit = (next) => this.pickerCommit(next);
    // A palette reference keeps its case: the named map is
    // case-sensitive, unlike hex codes and CSS colour keywords.
    const current =
      typeof value === 'string'
        ? value.startsWith('@')
          ? value
          : value.toLowerCase()
        : null;
    const palette = this.palette();

    // The palette: anchors first, then the named colors — the same
    // swatch grid the theme element picker shows, except a click
    // commits the `@name` spelling a colour span carries.
    const grid = el('div', 'tpick-swatches');
    const select = (spelling, swatch, title, chosen) => {
      const button = el('button', 'tpick-swatch');
      button.type = 'button';
      button.title = title;
      button.appendChild(swatch);
      if (chosen) button.classList.add('chosen');
      // A press must not move focus off the session's input: the blur
      // would read as a click away and end the session before the
      // click's commit lands (the heading menu's buttons do the same).
      button.addEventListener('mousedown', (event) => event.preventDefault());
      button.addEventListener('click', () => commit(spelling));
      grid.appendChild(button);
    };
    for (const name of ['Paper', 'Ink', 'Accent']) {
      if (!palette.anchors[name]) continue;
      const spelling = `@${name.toLowerCase()}`;
      select(spelling, swatchEl(name, palette), name.toLowerCase(), current === spelling);
    }
    for (const name of Object.keys(palette.named).sort((a, b) => a.localeCompare(b))) {
      select(`@${name}`, swatchEl({ Named: name }, palette), name, current === `@${name}`);
    }
    box.appendChild(grid);

    // The system picker, as the theme picker's custom row runs it:
    // commit on close ('change'), since a commit's rebuild would end a
    // drag; ticks ('input') only preview. The well takes #rrggbb only,
    // so a #rgb shorthand is expanded.
    const wellRow = el('div', 'tpick-row');
    const well = el('input');
    well.type = 'color';
    well.value = current?.startsWith('#')
      ? expandHex(current)
      : (paletteSpellingHex(current, palette) ?? '#000000');
    const hex = el('span', 'tpick-hex', well.value);
    well.addEventListener('input', () => {
      hex.textContent = well.value;
    });
    well.addEventListener('change', () => commit(well.value));
    wellRow.appendChild(well);
    wellRow.appendChild(hex);
    wellRow.appendChild(el('span', 'tpick-note', 'Custom'));
    box.appendChild(wellRow);

    // The CSS colour keywords as a collapsed, height-limited swatch
    // grid sorted by hue — 148 names is more than a dropdown can make
    // browsable, and the name is a hover tooltip where the palette's
    // swatches carry it too. The name is the spelling the span
    // carries; a worn name's swatch is marked. The accordion is the
    // theme tree's own: a tnode section whose `closed` attribute hides
    // the body and turns the twist.
    const cssSection = el('div', 'tpick-css tnode tnode-section');
    cssSection.setAttribute('closed', '');
    const cssHead = el('div', 'tnode-head');
    const twist = el('button', 'tnode-twist expandable');
    twist.type = 'button';
    twist.tabIndex = -1;
    twist.setAttribute('aria-label', 'Toggle CSS colors');
    cssHead.appendChild(twist);
    cssHead.appendChild(el('span', 'tnode-label', 'CSS colors'));
    // Same focus rule as the swatches: no press inside the picker may
    // blur the session's input.
    cssHead.addEventListener('mousedown', (event) => event.preventDefault());
    cssHead.addEventListener('click', () => cssSection.toggleAttribute('closed'));
    const cssGrid = el('div', 'tpick-swatches tpick-css-grid tnode-body');
    for (const name of CSS_COLORS_BY_HUE) {
      const button = el('button', 'tpick-swatch');
      button.type = 'button';
      button.title = name;
      button.appendChild(cssSwatchEl(name));
      if (current === name) button.classList.add('chosen');
      button.addEventListener('mousedown', (event) => event.preventDefault());
      button.addEventListener('click', () => commit(name));
      cssGrid.appendChild(button);
    }
    cssSection.appendChild(cssHead);
    cssSection.appendChild(cssGrid);
    box.appendChild(cssSection);
  }

  /** Caret rect (CSS px over the canvas) → the hidden input's position,
   *  so the IME candidate window opens at the caret. */
  placeInput(cursor) {
    if (!cursor) return;
    const canvas = document.getElementById('plot');
    this.labelInput.style.left = `${canvas.offsetLeft + cursor[0]}px`;
    this.labelInput.style.top = `${canvas.offsetTop + cursor[1]}px`;
    this.labelInput.style.height = `${Math.max(cursor[3], 14)}px`;
  }

  /** Reflect the caret's style in the bar's controls. */
  syncFormatBar(state) {
    this.lastLabelState = state;
    for (const button of this.formatBar.querySelectorAll('button[data-format]')) {
      // Code rides its own state field — the resolved style cannot
      // tell a `.code` span from any other monospace face.
      const on =
        button.dataset.format === 'code' ? state.code : state.style[button.dataset.format];
      button.setAttribute('aria-pressed', String(Boolean(on)));
    }
    // The "A" wears the caret's colour — a spelling the browser
    // resolves the same way the markdown span does, so a name tints as
    // readily as a hex code. No explicit colour leaves the CSS default,
    // the UI accent standing in for "auto".
    const worn =
      typeof state.color_value === 'string' && state.color_value !== ''
        ? state.color_value
        : null;
    this.colorToggle.setAttribute('aria-pressed', String(worn !== null));
    this.colorToggle.style.color =
      (worn && paletteSpellingHex(worn, this.palette())) || worn || '';
    // The A is the colour picker's chip: keep its control current with
    // the caret, and rebuild an open picker on the fresh value.
    this.colorToggle._ctl = {
      kind: 'labelcolor',
      value: worn,
      nullable: true,
      label: 'Text colour',
      commit: (next) => this.labelColorCommit(next),
    };
    if (this.picker?.key === 'label-color') this.refreshPicker();
    // Don't clobber the field mid-edit; its own change handler
    // applies and clears it.
    if (document.activeElement !== this.sizePicker) {
      this.sizePicker.value = state.size ?? '';
    }
    const block = state.block ?? {};
    const level = block.heading ?? null;
    // The button wears the caret's level; the open menu marks it too,
    // so picking it again reads as the toggle-off it is.
    this.headingBtn.setAttribute('aria-pressed', String(level !== null));
    this.headingBtn.innerHTML = level ? `<b>H${level}</b>` : '<b>H</b>';
    // The link button wears the caret's link: active while one is
    // worn, when pressing it removes the link rather than asking for
    // a URL — the title says which click it is.
    this.linkBtn.setAttribute('aria-pressed', String(Boolean(state.link)));
    this.linkBtn.title = state.link ? 'Remove link' : 'Insert link';
    for (const item of this.headingMenu.querySelectorAll('button[data-level]')) {
      item.setAttribute('aria-pressed', String(parseInt(item.dataset.level, 10) === level));
    }
    // The Custom styles section marks the classes the caret wears
    // (and reveals itself when any is worn).
    this.syncClassSection();
    for (const button of this.formatBar.querySelectorAll('button[data-block]')) {
      const spec = JSON.parse(button.dataset.block);
      const on =
        typeof spec === 'object' && spec !== null && 'heading' in spec
          ? block.heading === spec.heading
          : typeof spec === 'string' && spec !== 'horizontal_rule'
            ? Boolean(block[spec])
            : false;
      button.setAttribute('aria-pressed', String(on));
    }
  }

  /** Open one of the format bar's dropdown menus below its anchor,
   *  closing on the next press anywhere else. Fixed positioning: the
   *  button group's overflow would clip a menu laid out inside it.
   *  The left edge clamps into the window — the link menu is wider
   *  than its button and would otherwise overflow to the right. */
  openBarMenu(menu, anchor) {
    this.closeBarMenu();
    const rect = anchor.getBoundingClientRect();
    // Shown before measuring: a hidden menu has no width.
    menu.hidden = false;
    menu.style.left = `${Math.max(8, Math.min(rect.left, window.innerWidth - menu.offsetWidth - 8))}px`;
    menu.style.top = `${rect.bottom + 4}px`;
    this.openMenu = menu;
    this.menuAway = (event) => {
      if (menu.contains(event.target)) return;
      if (event.target === anchor) return;
      this.closeBarMenu();
    };
    document.addEventListener('mousedown', this.menuAway);
  }

  /** Dismiss the open bar menu and its away listener, if any. */
  closeBarMenu() {
    if (!this.openMenu) return;
    this.openMenu.hidden = true;
    this.openMenu = null;
    document.removeEventListener('mousedown', this.menuAway);
  }

  // ─── Theme registry ───────────────────────────────────────────────

  /** Sync the themes bar with the scope's provenance: the base
   *  theme's name (or "Document theme" when the base is the file's
   *  own), the applied parts fanned as a stack beneath it in
   *  application order, and the buttons' enabled state. In a patch
   *  scope the base and export go inert — a patch inherits the
   *  composition's theme — and only the parts stack operates. */
  async refreshThemesBar() {
    const scope = this.scopeParam();
    let info = null;
    try {
      info = await invoke('theme_info', { scope });
    } catch {
      // No document — the bars stay disabled.
    }
    this.themeInfo = info;
    const patch = scope !== null;
    this.themesPicker.disabled = patch || info === null;
    this.themesExport.disabled = patch || info === null;
    this.partsAdd.disabled = info === null;
    this.themesBase.textContent = patch
      ? 'Inherit from composition'
      : (info?.base ?? 'Document theme');
    this.partsStack.querySelectorAll('.part-layer').forEach((layer) => layer.remove());
    const parts = info?.parts ?? [];
    parts.forEach((name, index) => {
      const layer = el('span', 'part-layer');
      layer.appendChild(el('span', 'part-name', name));
      const clear = el('button', '', '×');
      clear.type = 'button';
      clear.title = `Remove ${name}`;
      clear.addEventListener('click', () => this.removeThemePart(index));
      layer.appendChild(clear);
      this.partsStack.insertBefore(layer, this.partsAdd);
    });
  }

  /** One row of a themes dropdown: a title, an optional dimmed
   *  description under it, and a click that closes the menu first. */
  themeMenuRow(title, desc, onClick) {
    const row = el('button', 'tmenu-row', title);
    row.type = 'button';
    if (desc) row.appendChild(el('span', 'tmenu-desc', desc));
    row.addEventListener('click', () => {
      this.closeThemesMenu();
      onClick();
    });
    return row;
  }

  /** Open `menu` below `anchor`, dismissing on the next press outside
   *  it. The element lives on `document.body`: the panel clips what
   *  overflows it. */
  openThemesMenu(menu, anchor, kind) {
    this.closeThemesMenu();
    document.body.appendChild(menu);
    // Clamp against the window's right edge — the bar's buttons are
    // near it, and the panel's own edge is never far.
    const left = Math.min(
      anchor.getBoundingClientRect().left,
      window.innerWidth - menu.offsetWidth - 8,
    );
    menu.style.left = `${Math.max(8, left)}px`;
    menu.style.top = `${anchor.getBoundingClientRect().bottom + 4}px`;
    this.themesMenu = menu;
    this.themesMenuKind = kind;
    this.themesMenuAway = (event) => {
      if (menu.contains(event.target)) return;
      // contains, not ===: the press lands on a span inside the
      // button, and treating that as an away-press makes the button's
      // own click reopen the menu it just closed.
      if (anchor.contains(event.target)) return;
      this.closeThemesMenu();
    };
    document.addEventListener('mousedown', this.themesMenuAway);
  }

  /** Dismiss the themes dropdown and its away listener, if any. */
  closeThemesMenu() {
    if (!this.themesMenu) return;
    this.themesMenu.remove();
    this.themesMenu = null;
    this.themesMenuKind = null;
    document.removeEventListener('mousedown', this.themesMenuAway);
  }

  /** The three menu buttons share one dropdown: pressed while its own
   *  menu is open it closes, pressed while another's is it re-aims. */
  toggleThemesMenu(kind) {
    if (this.themesMenuKind === kind) {
      this.closeThemesMenu();
      return;
    }
    if (kind === 'picker') this.openThemePickerMenu();
    else if (kind === 'parts') this.openPartsMenu();
    else this.openThemeExportMenu();
  }

  /** The theme picker: the complete themes only — built-in variants
   *  first, then the theme-kind registry entries, then the file
   *  import. Theme parts are the parts row's business. The scan runs
   *  as the menu opens, so a file dropped into a theme folder appears
   *  at once. */
  async openThemePickerMenu() {
    let list;
    try {
      list = await invoke('list_themes');
    } catch (error) {
      this.notify.warn(String(error));
      return;
    }
    const menu = el('div', 'themes-menu');
    // A named base replaced the document's own theme, which is kept
    // aside for exactly this row.
    if (this.themeInfo?.base) {
      menu.appendChild(el('div', 'tmenu-head', 'This document'));
      menu.appendChild(
        this.themeMenuRow('Document theme', 'The theme this file came with', () =>
          this.applyTheme({ document: true }),
        ),
      );
    }
    menu.appendChild(el('div', 'tmenu-head', 'Built-in'));
    for (const builtin of list.builtins) {
      menu.appendChild(
        this.themeMenuRow(builtin.label, null, () => this.applyTheme({ builtin: builtin.name })),
      );
    }
    const themes = list.themes.filter((theme) => theme.kind === 'theme');
    if (themes.length > 0) {
      menu.appendChild(el('div', 'tmenu-head', 'Registry'));
      for (const theme of themes) {
        const row = this.themeMenuRow(
          theme.version ? `${theme.name} ${theme.version}` : theme.name,
          theme.description,
          () => this.applyTheme({ name: theme.name }),
        );
        row.title = theme.path;
        menu.appendChild(row);
      }
    }
    if (list.shadowed.length > 0) {
      const n = list.shadowed.length;
      menu.appendChild(
        el(
          'div',
          'tmenu-note',
          `${n} theme${n === 1 ? '' : 's'} shadowed by an earlier theme folder`,
        ),
      );
    }
    menu.appendChild(el('hr', 'tmenu-rule'));
    menu.appendChild(
      this.themeMenuRow('Import from file…', 'A theme YAML file or _brand.yml', () =>
        this.importTheme(),
      ),
    );
    this.openThemesMenu(menu, this.themesPicker, 'picker');
  }

  /** The add-part menu: every part-kind registry entry, layered over
   *  the base in pick order. */
  async openPartsMenu() {
    let list;
    try {
      list = await invoke('list_themes');
    } catch (error) {
      this.notify.warn(String(error));
      return;
    }
    const menu = el('div', 'themes-menu');
    const parts = list.themes.filter((theme) => theme.kind === 'part');
    if (parts.length === 0) {
      menu.appendChild(el('div', 'tmenu-note', 'No theme parts in the registry'));
    }
    for (const part of parts) {
      const row = this.themeMenuRow(
        part.version ? `${part.name} ${part.version}` : part.name,
        part.description,
        () => this.applyTheme({ name: part.name }),
      );
      row.title = part.path;
      menu.appendChild(row);
    }
    menu.appendChild(el('hr', 'tmenu-rule'));
    menu.appendChild(
      this.themeMenuRow('Import from file…', 'A theme part YAML file', () => this.importTheme()),
    );
    this.openThemesMenu(menu, this.partsAdd, 'parts');
  }

  /** The export menu: the three YAML shapes, each through the
   *  metadata sheet first. The extends mode measures against the base
   *  the theme was picked from, so it waits on a base with provenance;
   *  the part names no base and diffs against the document's own theme,
   *  so it is always available. */
  openThemeExportMenu() {
    const canDiff = Boolean(this.themeInfo?.can_diff);
    const menu = el('div', 'themes-menu');
    menu.appendChild(
      this.themeMenuRow('Standalone file', 'A complete, self-contained theme', () =>
        this.openThemeMeta('standalone'),
      ),
    );
    const diff = this.themeMenuRow(
      'Extends the base',
      canDiff ? 'Only the differences, with extends' : 'Pick a base theme first',
      () => this.openThemeMeta('diff'),
    );
    diff.disabled = !canDiff;
    menu.appendChild(diff);
    menu.appendChild(
      this.themeMenuRow('Theme part', 'The differences, naming no base', () =>
        this.openThemeMeta('part'),
      ),
    );
    this.openThemesMenu(menu, this.themesExport, 'export');
  }

  /** Apply a picker selection: `{name}` for a registry theme,
   *  `{builtin}` for a variant, to the sidebar's current scope.
   *  Whether it lands as base or layer is the theme's own kind — the
   *  answer says which happened. */
  async applyTheme(selection) {
    // A pending edit lands first: arriving after, it would overwrite the
    // swap with the theme it replaced.
    await this.flush();
    let applied;
    try {
      applied = await invoke('apply_theme', { ...selection, scope: this.scopeParam() });
    } catch (error) {
      this.notify.warn(String(error));
      return;
    }
    // A brand import's font-priming failures: the theme applied, these
    // families render with the fallback chain.
    if (applied?.fonts?.length) {
      this.notify.warn(`Some fonts did not resolve: ${applied.fonts.join('; ')}`);
    }
    await this.afterRegistryChange();
  }

  /** Import a theme file or `_brand.yml` into the current scope; a
   *  cancelled dialog answers null and changes nothing. */
  async importTheme() {
    await this.flush();
    let applied;
    try {
      applied = await invoke('import_theme', { scope: this.scopeParam() });
    } catch (error) {
      this.notify.warn(String(error));
      return;
    }
    if (applied === null) return;
    if (applied.fonts?.length) {
      this.notify.warn(`Some fonts did not resolve: ${applied.fonts.join('; ')}`);
    }
    await this.afterRegistryChange();
  }

  /** Remove the theme part at `index` from the scope's layers. */
  async removeThemePart(index) {
    await this.flush();
    try {
      await invoke('remove_theme_part', { index, scope: this.scopeParam() });
    } catch (error) {
      this.notify.warn(String(error));
      return;
    }
    await this.afterRegistryChange();
  }

  /** A registry change swapped the whole theme at once: reload the
   *  tree, sync the bar and redraw. The undo history no longer
   *  describes the theme and the document differs from disk whatever
   *  the sidebar does next, so the saved baseline is invalidated —
   *  `isDirty` then holds until a save, matching the star Rust already
   *  set. */
  async afterRegistryChange() {
    // The registry action replaces the theme wholesale; the YAML view
    // would otherwise hold a document diffed against the old base.
    if (this.yamlMode) await this.setYamlMode(false);
    if (await this.load()) this.savedJson = '';
    await this.refreshThemesBar();
    this.refreshView();
  }

  /** Open the metadata sheet for an export in `mode`, fields blank:
   *  the document is about the new theme, not the base it came from. */
  openThemeMeta(mode) {
    this.metaMode = mode;
    this.metaName.value = '';
    this.metaDesc.value = '';
    this.metaVersion.value = '';
    this.metaDialog.showModal();
    this.metaName.focus();
  }

  /** Write the theme as YAML in `mode`, with the metadata sheet's
   *  keys; a cancelled save dialog answers null and writes nothing. */
  async exportTheme(mode) {
    const blank = (value) => (value.trim() === '' ? null : value.trim());
    const meta = {
      name: blank(this.metaName.value),
      description: blank(this.metaDesc.value),
      version: blank(this.metaVersion.value),
    };
    let written;
    try {
      written = await invoke('export_theme', { mode, meta });
    } catch (error) {
      this.notify.warn(String(error));
      return;
    }
    if (written !== null) this.notify.toast(`Theme exported to ${written}`);
  }

  /** Sync the Custom styles section with the sheet and the caret's
   *  worn classes: rebuild the rows when the sheet's custom entries
   *  changed, then mark what the caret wears. The sheet is
   *  document-global — read the document theme's entries (not the
   *  patch scope's sparse override, which starts empty), with any
   *  override entries layered on top. */
  syncClassSection() {
    const documentEntries = getAt(this.documentTheme ?? {}, ['rich_text'])?.entries ?? {};
    const overrideEntries =
      this.scope === 'document'
        ? {}
        : (getAt(this.theme ?? {}, ['rich_text'])?.entries ?? {});
    const entries = { ...documentEntries, ...overrideEntries };
    const names = Object.keys(entries)
      .filter((name) => !RESERVED_SHEET_KEYS.has(name) && !name.startsWith('#'))
      .sort((a, b) => a.localeCompare(b));
    this.classSection.hidden = names.length === 0;
    if (names.length === 0) return;
    const key = names.map((name) => `${name}:${richDeltaSummary(entries[name])}`).join('\n');
    if (key !== this.classRowsKey) {
      this.classRowsKey = key;
      this.classList.replaceChildren();
      for (const name of names) {
        const row = el('div', 'class-row');
        row.appendChild(el('span', 'class-name', name));
        const sum = richDeltaSummary(entries[name]);
        if (sum) row.appendChild(el('span', 'class-sum', sum));
        // One segmented control for the two scopes, like the bar's
        // button groups — either side toggles independently, since a
        // caret can wear the class both ways at once.
        const toggle = el('span', 'class-toggle');
        for (const scope of ['span', 'block']) {
          const chip = el('button', 'class-chip', scope === 'span' ? 'Inline' : 'Block');
          chip.type = 'button';
          chip.dataset.class = name;
          chip.dataset.scope = scope;
          chip.title = `${scope === 'span' ? 'Span' : 'Block'} class “${name}”`;
          chip.addEventListener('mousedown', (event) => event.preventDefault());
          chip.addEventListener('click', () => {
            this.sessionOp({
              kind: 'format',
              format: scope === 'span' ? { class: name } : { block_class: name },
            });
            this.labelInput.focus();
          });
          toggle.appendChild(chip);
        }
        row.appendChild(toggle);
        this.classList.appendChild(row);
      }
    }
    const wornSpan = new Set(this.lastLabelState?.classes ?? []);
    const wornBlock = new Set(this.lastLabelState?.block?.classes ?? []);
    for (const chip of this.classList.querySelectorAll('.class-chip')) {
      const worn =
        chip.dataset.scope === 'span'
          ? wornSpan.has(chip.dataset.class)
          : wornBlock.has(chip.dataset.class);
      chip.setAttribute('aria-pressed', String(worn));
    }
    // Worn classes reveal the section; a manual collapse stands.
    if ((wornSpan.size > 0 || wornBlock.size > 0) && !this.classListTouched) {
      this.classListOpen = true;
    }
    this.classList.hidden = !this.classListOpen;
    this.classSection.toggleAttribute('closed', !this.classListOpen);
  }

  /** Enable the bar's controls while a session is open, disable them
   *  (and say why) when none is — a click with no session would
   *  otherwise no-op silently. */
  setBarEnabled(on) {
    if (!on) this.closeBarMenu();
    this.formatBar.classList.toggle('off', !on);
    for (const control of this.formatBar.querySelectorAll('button, input, select')) {
      control.disabled = !on;
    }
    this.editingIndicator.textContent = on
      ? this.editingIndicator.textContent
      : 'No label selected.';
  }

  /** Which label the bar's edits land on. */
  setEditingLabel(slot) {
    this.editingIndicator.textContent = slot
      ? `Editing: ${slotLabel(slot.field)}`
      : 'No label selected.';
  }

  /** Keystrokes, IME and paste for the session, captured by the hidden
   *  input. Everything visible is painted by Rust; the input's own
   *  content is always reset to empty. */
  wireLabelInput() {
    const input = this.labelInput;

    input.addEventListener('beforeinput', (event) => {
      if (!this.session) return;
      event.preventDefault();
      switch (event.inputType) {
        case 'insertText':
          this.sessionOp({ kind: 'insert_text', text: event.data ?? '' });
          break;
        case 'insertParagraph':
        case 'insertLineBreak':
          // Paragraph break; a list or quote line continues its marker.
          this.sessionOp({ kind: 'insert_paragraph' });
          break;
        case 'deleteContentBackward':
          this.sessionOp({ kind: 'delete_backward' });
          break;
        case 'deleteContentForward':
          this.sessionOp({ kind: 'delete_forward' });
          break;
        // Composition commits arrive on compositionend; pastes on the
        // paste event.
        default:
          break;
      }
    });

    input.addEventListener('keydown', (event) => {
      if (!this.session) return;
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        this.endLabelSession(true);
        return;
      }
      if (event.isComposing) return;
      if (event.key === 'Backspace' || event.key === 'Delete') {
        // Handled at the key, not beforeinput: the input is always empty,
        // and WebKit fires no deleteContent* beforeinput when there is
        // nothing in the field to delete.
        event.preventDefault();
        this.sessionOp({
          kind: event.key === 'Backspace' ? 'delete_backward' : 'delete_forward',
        });
        return;
      }
      const mod = event.metaKey || event.ctrlKey;
      if (mod) {
        const format = { b: 'bold', i: 'italic', u: 'underline' }[event.key.toLowerCase()];
        if (format) {
          event.preventDefault();
          this.sessionOp({ kind: 'format', format });
          return;
        }
        if (event.shiftKey && event.key.toLowerCase() === 'x') {
          event.preventDefault();
          this.sessionOp({ kind: 'format', format: 'strikethrough' });
          return;
        }
      }
      const dir = {
        ArrowLeft: mod ? 'line_start' : event.altKey ? 'word_left' : 'left',
        ArrowRight: mod ? 'line_end' : event.altKey ? 'word_right' : 'right',
        ArrowUp: mod ? 'document_start' : 'up',
        ArrowDown: mod ? 'document_end' : 'down',
        Home: 'line_start',
        End: 'line_end',
      }[event.key];
      if (dir) {
        event.preventDefault();
        this.sessionOp({ kind: 'move', dir, extend: event.shiftKey });
      }
    });

    input.addEventListener('compositionupdate', (event) => {
      if (this.session) this.sessionOp({ kind: 'preedit', text: event.data ?? '' });
    });
    input.addEventListener('compositionend', (event) => {
      if (!this.session) return;
      // The paired insertFromComposition beforeinput is suppressed
      // above; the committed string lands here.
      this.sessionOp({ kind: 'preedit', text: '' });
      if (event.data) this.sessionOp({ kind: 'insert_text', text: event.data });
    });

    input.addEventListener('paste', (event) => {
      if (!this.session) return;
      event.preventDefault();
      const text = event.clipboardData?.getData('text/plain') ?? '';
      if (text) this.sessionOp({ kind: 'insert_text', text });
    });

    // Clicking away — anywhere the input's blur reaches — commits.
    // Focus landing inside the format bar (the size field) or the
    // colour picker is not clicking away, so the session survives it —
    // and nor is a press that began in the bar, whatever focus did.
    input.addEventListener('blur', () => {
      setTimeout(() => {
        if (!this.session) return;
        if (this.barPointerDown) return;
        if (this.fileDialogOpen) return;
        if (this.formatBar.contains(document.activeElement)) return;
        if (this.pickerEl?.contains(document.activeElement)) return;
        this.endLabelSession(true);
      });
    });
  }

  /** A bare-canvas click in label-edit mode (app.js routes it here):
   *  activate the scope under the cursor so the list shows its slots. */
  async handleEditClick(x, y) {
    let hit = null;
    try {
      hit = await invoke('pick_theme_element', { x, y });
    } catch {
      return;
    }
    if (!hit) return;
    const scope = hit.patch ?? 'document';
    if (scope !== this.scope) await this.setScope(scope);
  }

  /**
   * Open the panel, filter to `path`, and flash the matching node. This is
   * what clicking an element in the plot funnels into.
   */
  focusPath(path) {
    this.show();
    // A pick path the schema doesn't cover: land on the nearest ancestor it
    // does and say so, rather than filtering the tree to nothing.
    let target = path;
    let notice = null;
    if (!this.byPath.get(target)) {
      const segments = path.split('.');
      let ancestor = null;
      while (segments.length > 1 && !ancestor) {
        segments.pop();
        ancestor = this.byPath.get(segments.join('.'));
      }
      notice = ancestor
        ? `“${path}” has no editor of its own — showing the nearest section that covers it.`
        : `“${path}” isn't covered by the theme editor.`;
      if (ancestor) target = segments.join('.');
    }
    this.filter.value = target;
    // Expand the node's ancestors so the filtered render shows it.
    let node = this.byPath.get(target);
    while (node) {
      this.open.add(node.path);
      node = this.parentOf(node.path);
    }
    this.render();
    if (notice) this.tree.prepend(el('p', 'tnode-inherits', notice));
    const found = this.tree.querySelector(`[data-path="${CSS.escape(target)}"]`);
    if (found) {
      found.scrollIntoView({ block: 'center' });
      found.classList.add('lit');
      setTimeout(() => found.classList.remove('lit'), 1600);
    }
  }

  /** The schema node above `path`, via the section membership. */
  parentOf(path) {
    for (const section of this.sections) {
      const found = findParent(section, path);
      if (found !== undefined) return found;
    }
    return null;

    function findParent(node, target) {
      for (const child of node.children) {
        if (child.path === target) return node;
        const deeper = findParent(child, target);
        if (deeper !== undefined) return deeper;
      }
      return undefined;
    }
  }

  // ─── Rendering ──────────────────────────────────────────────────────────

  render() {
    // An edit re-renders, but rebuilding the tree mid-gesture destroys the
    // control under the user's pointer — a spinner being clicked, a slider
    // being dragged — eating every click after the first. Defer while such
    // an editor holds focus; the focusout listener re-renders once it
    // leaves. Selects are excluded: their change fires after the native
    // popup closes, so the gesture is over and the rebuild is safe.
    // Checkboxes are out too: their
    // click is complete when change fires, and the override toggle's rebuild
    // is what swaps a row between "unset" and its editor. (Twisties are
    // <button>s, so expand/collapse re-renders immediately.)
    const active = document.activeElement;
    if (active && this.tree.contains(active) && active.matches('input:not([type=checkbox]), textarea')) {
      this.renderPending = true;
      return;
    }
    this.renderPending = false;
    this.tree.textContent = '';
    if (this.theme === null) {
      this.tree.appendChild(el('p', 'tnode-inherits', 'No document open.'));
      return;
    }
    const query = this.filter.value.trim();
    for (const section of this.sections) {
      const rendered = this.renderNode(section, query, 0);
      if (rendered) this.tree.appendChild(rendered);
    }
    this.fitWidth();
  }

  /** Grow-only width: raise the panel's basis to what the tree's rows
   *  actually need, never lower it. The width settles at the widest the
   *  tree has required — the "max required width" — instead of breathing
   *  with each expand, collapse or search. The CSS floor keeps the
   *  content's automatic minimum from doing this on its own, which is what
   *  made the width jump; hidden or wrapped content asks for nothing. */
  fitWidth() {
    if (this.root.hidden) return;
    const styles = getComputedStyle(this.root);
    const chrome =
      parseFloat(styles.paddingLeft) +
      parseFloat(styles.paddingRight) +
      parseFloat(styles.borderLeftWidth);
    const needed = Math.min(
      this.tree.scrollWidth + chrome,
      window.innerWidth * MAX_PANEL_SHARE,
    );
    if (needed > parseFloat(styles.flexBasis)) {
      this.root.style.flexBasis = `${needed}px`;
      this.root.style.minWidth = `${needed}px`;
    }
  }

  /** A label edit is an edit: same undo snapshot, same debounced apply.
   *  `loc` is a Labels-JSON path — `["title"]`, `["axis","left"]`,
   *  `["legends",2,"title"]` — as the label slots report it. */
  editLabel(loc, value) {
    this.recordEdit(`labels.${loc.join('.')}`);
    setAt(this.labels, loc, value);
    this.render();
    this.scheduleApply();
  }

  /**
   * Render a node, or return null when the filter excludes it and every
   * descendant. Matching nodes keep their ancestors visible.
   */
  renderNode(node, query, depth) {
    let matched = query ? fuzzyMatch(`${node.label} ${node.path}`, query) : null;
    // Rich-text selector names live in the document, not the schema: a query
    // naming one must keep the section visible (an empty index list still
    // counts as a match but highlights nothing).
    if (node.kind === 'richtext' && query && !matched) {
      const names = Object.keys(getAt(this.theme, node.json)?.entries ?? {});
      if (names.some((name) => fuzzyMatch(name, query))) matched = [];
    }
    // Same for the palette's named colors.
    if (node.kind === 'named' && query && !matched) {
      const names = Object.keys(getAt(this.theme, node.json) ?? {});
      if (names.some((name) => fuzzyMatch(name, query))) matched = [];
    }
    // And for the legend variants' names.
    if (node.kind === 'lvariants' && query && !matched) {
      if (
        this.variantEntries(node).some(({ name }) => fuzzyMatch(name, query))
      )
        matched = [];
    }
    // A 'flat' group renders its scalar children as rows in its own body;
    // non-scalar children (the palette's named group) recurse as usual.
    const flat = node.kind === 'flat';
    const childNodes = node.children;
    const flatRows = flat
      ? childNodes.filter(
          (child) =>
            child.kind === 'scalar' &&
            (!query || matched || fuzzyMatch(`${child.label} ${child.path}`, query)),
        )
      : [];
    const kids = childNodes
      .filter((child) => !flat || child.kind !== 'scalar')
      .map((child) => this.renderNode(child, query, depth + 1))
      .filter(Boolean);
    const visible = flatRows.length + kids.length;
    if (query && !matched && visible === 0) return null;

    const box = el('div', 'tnode');
    box.dataset.path = node.path;
    box.style.setProperty('--depth', depth);
    // Top-level sections read as titles, not tree rows — see the CSS.
    if (depth === 0) box.classList.add('tnode-top');
    // Collapsible containers at any depth trail their chevron at the right;
    // editable leaves keep the tree's left twist.
    // The entry-list nodes (named colors, rich-text selectors, legend
    // variants) hold their entries as body rows but read as sections of
    // their parent, so they take the section style.
    if (['section', 'named', 'richtext', 'lvariants'].includes(node.kind))
      box.classList.add('tnode-section');

    const head = el('div', 'tnode-head');
    const expandable = visible > 0 || node.kind !== 'section';
    const twist = el('button', 'tnode-twist');
    if (expandable) twist.classList.add('expandable');
    twist.type = 'button';
    twist.tabIndex = -1;
    head.appendChild(twist);

    const label = el('span', 'tnode-label');
    if (matched) {
      // Highlight the matched characters of the label.
      const text = node.label;
      const inLabel = new Set(matched.filter((i) => i < text.length));
      let i = 0;
      while (i < text.length) {
        let j = i;
        const marked = inLabel.has(i);
        while (j < text.length && inLabel.has(j) === marked) j++;
        label.appendChild(
          marked ? el('mark', '', text.slice(i, j)) : document.createTextNode(text.slice(i, j)),
        );
        i = j;
      }
    } else {
      label.textContent = node.label;
    }
    head.appendChild(label);

    if (node.kind === 'text' || node.kind === 'line' || node.kind === 'rect') {
      if (!node.root) head.appendChild(this.elementBadge(node));
    }

    box.appendChild(head);

    const isOpen = this.open.has(node.path) || (query && (matched || visible > 0));
    if (!isOpen) box.setAttribute('closed', '');
    const toggle = () => {
      if (this.open.has(node.path)) this.open.delete(node.path);
      else this.open.add(node.path);
      this.render();
      // Nodes also render inside the picker's variant frame, which the tree
      // rebuild does not touch — refresh it too or a twist there is dead.
      this.refreshPicker();
    };
    twist.addEventListener('click', (event) => {
      event.stopPropagation();
      toggle();
    });
    head.addEventListener('click', () => {
      if (expandable) toggle();
    });

    if (flat) {
      const flatBody = el('div', 'tnode-body');
      for (const child of flatRows) flatBody.appendChild(this.flatRow(child));
      box.appendChild(flatBody);
    } else if (node.kind !== 'section') {
      const body = el('div', 'tnode-body');
      this.fillBody(body, node);
      box.appendChild(body);
    }
    if (kids.length > 0) {
      const wrap = el('div', 'tnode-kids');
      for (const kid of kids) wrap.appendChild(kid);
      box.appendChild(wrap);
    }
    return box;
  }

  /**
   * The element's Blank toggle, as an eye in the node header: open when the
   * slot draws, crossed out when it's blanked. Set versus Inherit is
   * implicit in the fields — an element with nothing set is Inherit (see
   * commitElementBody) — so the eye is the only state control the header
   * carries. Blanking stashes the body aside; un-blanking restores it.
   */
  elementBadge(node) {
    const blank = elementState(getAt(this.theme, node.json)) === 'Blank';
    const eye = el('button', blank ? 'tnode-eye off' : 'tnode-eye');
    eye.type = 'button';
    eye.title = blank ? 'Hidden — click to show' : 'Visible — click to hide';
    eye.innerHTML = blank ? EYE_OFF_SVG : EYE_SVG;
    eye.addEventListener('click', (event) => {
      event.stopPropagation();
      // Blanking discards the body from the JSON, so it's stashed aside and
      // un-blanking restores it — visibility toggling is expected to be
      // lossless. The stash is session-side, keyed by scope and slot.
      const key = `${this.scope}:${node.json.join('.')}`;
      // Read at click time, not render time: an eye outside the tree (a
      // picker frame) can outlive the state it was drawn for, and a stale
      // "visible" would stash 'Blank' itself as the body to restore.
      if (elementState(getAt(this.theme, node.json)) === 'Blank') {
        const restore = this.blanked.get(key);
        this.blanked.delete(key);
        // A stashed "Inherit" (or nothing) deletes the key in patch scope —
        // absent is what inherits the document layer there.
        const back =
          restore != null && (restore !== 'Inherit' || this.scope === 'document')
            ? restore
            : this.scope !== 'document'
              ? undefined
              : 'Inherit';
        this.edit(node.json, back);
      } else {
        this.blanked.set(key, getAt(this.theme, node.json));
        this.edit(node.json, 'Blank');
      }
    });
    return eye;
  }

  /**
   * Change an element's state. Patch scope: "Inherit" removes the key
   * from the override — absent is what inherits the document layer there.
   * (Writing the "Inherit" marker would skip the document's own element and
   * cascade straight to the roots.) "Set" seeds from the document's body,
   * since the override replaces the element wholesale.
   */
  setElementState(node, state) {
    const next =
      state === 'Set'
        ? { Set: this.bodySeed(node) }
        : this.scope !== 'document' && state === 'Inherit'
          ? undefined
          : state;
    this.edit(node.json, next);
  }

  /** The editor area of one node: fields and the inheritance line. */
  fillBody(body, node) {
    if (node.kind === 'scalar') {
      this.fillScalar(body, node);
      return;
    }
    if (node.kind === 'richtext') {
      this.fillRichText(body, node);
      return;
    }
    if (node.kind === 'named') {
      this.fillNamed(body, node);
      return;
    }
    if (node.kind === 'lvariants') {
      this.fillLVariants(body, node);
      return;
    }
    if (node.kind === 'sequence') {
      this.fillSequence(body, node);
      return;
    }

    const value = getAt(this.theme, node.json);

    // The Inherit / Blank / Set tri-state lives on the header badge (see
    // elementBadge); root elements have none, being always concrete.
    if (!node.root) {
      const state = elementState(value);

      if (state === 'Blank') {
        body.appendChild(el('p', 'tnode-inherits', 'Hidden — nothing is drawn for this slot.'));
        return;
      }
      if (state === 'Inherit') {
        body.appendChild(el('p', 'tnode-inherits', this.inheritanceNote(node)));
        // Fields show what inheritance produces; checking a field's override
        // box flips the element to Set with just that field overridden.
        for (const field of fieldsForNode(node)) {
          body.appendChild(this.fieldRow(node, field, null));
        }
        return;
      }
    }

    for (const field of fieldsForNode(node)) {
      body.appendChild(this.fieldRow(node, field, elementBody(value)));
    }
    if (!node.root) {
      body.appendChild(el('p', 'tnode-inherits', this.inheritanceNote(node)));
    }
  }

  /** The JSON layers inheritance resolves through, nearest first: the
   *  patch's override and then the document theme in patch scope, the
   *  document theme alone otherwise. */
  layers() {
    return this.scope === 'document' ? [this.theme] : [this.theme, this.documentTheme];
  }

  /** "Inherits from …" line naming the nearest concrete ancestor. */
  inheritanceNote(node) {
    const layers = this.layers();
    for (let layer = 0; layer < layers.length; layer++) {
      const suffix = layer === 0 ? '' : ' (document)';
      for (const ancestor of node.chain) {
        const target = this.byPath.get(ancestor);
        if (!target) continue;
        const value = getAt(layers[layer], target.json);
        if (elementState(value) === 'Set') {
          return `Inherits from ${target.label} (${ancestor})${suffix}.`;
        }
        if (elementState(value) === 'Blank') {
          return `Hidden by ${target.label} (${ancestor})${suffix} — blank there stops the cascade.`;
        }
      }
    }
    return 'Resolves to the built-in defaults.';
  }

  /**
   * One field row. `bodyValue` is the element's Set body, or null when the
   * element itself is Inherit — the row then previews the inherited value,
   * and checking the override box materializes the element as Set. Every
   * field is Option<>: a checked override box means "this field has a value
   * here".
   */
  fieldRow(node, field, bodyValue) {
    // The sides field is virtual — it edits the four per-side arrays at
    // once — so it has no single value to toggle: the chip is always
    // there, like the Vec fields below.
    if (field.type === 'sides') {
      const row = el('div', 'field');
      row.appendChild(el('label', '', field.label));
      row.appendChild(
        this.sidesEditor(
          sidesFromBody(bodyValue),
          (next) => {
            const body = structuredClone(this.bodySeed(node));
            sidesToBody(body, next ?? [null, null, null, null]);
            this.commitElementBody(node, body);
          },
          {
            key: `field:${this.scope}:${node.json.join('.')}:${field.key}`,
            label: `${node.label} › ${field.label}`,
          },
        ),
      );
      return row;
    }
    // Vec fields (font features/axes) are not Option<>-style overrides: the
    // wire carries them as [] and they merge by tag, so there is nothing to
    // toggle — the chip is always there and the picker edits the list.
    if (isVecField(field)) {
      const row = el('div', 'field');
      row.appendChild(el('label', '', field.label));
      const stored = bodyValue != null ? fieldGet(bodyValue, field.key) : null;
      row.appendChild(
        this.editor(
          field,
          Array.isArray(stored) ? stored : [],
          (next) => {
            const body = structuredClone(this.bodySeed(node));
            fieldSet(body, field.key, next);
            this.commitElementBody(node, body);
          },
          {
            key: `field:${this.scope}:${node.json.join('.')}:${field.key}`,
            label: `${node.label} › ${field.label}`,
            element: bodyValue,
          },
        ),
      );
      return row;
    }
    const stored = bodyValue == null ? null : fieldGet(bodyValue, field.key);
    const current = fieldIsUnset(field, stored) ? null : stored;
    const effective =
      current != null
        ? { value: current, source: null }
        : this.resolveField(node, field);

    const row = el('div', 'field');
    row.appendChild(el('label', '', field.label));

    const toggle = el('input', 'override');
    toggle.type = 'checkbox';
    toggle.checked = current != null;
    toggle.title = current != null ? 'Clear this field (inherit)' : 'Override this field';
    const applyToggle = () => {
      // An Inherit element has no body yet: start from one. Patch scope
      // seeds from the document layer's body rather than an empty one —
      // ThemePart replaces an element wholesale, so a body built from
      // scratch would silently drop the document's other fields.
      const body = structuredClone(this.bodySeed(node));
      // Unchecking a Vec field writes [], never null: the wire type is a
      // plain Vec<>, which null does not deserialize as.
      fieldSet(
        body,
        field.key,
        toggle.checked ? defaultFor(field, effective.value) : isVecField(field) ? [] : null,
      );
      this.commitElementBody(node, body);
    };
    toggle.addEventListener('change', applyToggle);

    if (current == null) {
      row.classList.add('inheriting');
      // The inherited value is itself an override affordance: clicking it
      // checks the box.
      const shown = el('button', 'inherited', summarize(effective.value));
      shown.type = 'button';
      shown.title = effective.source
        ? `from ${effective.source} — click to override`
        : 'Click to override';
      shown.addEventListener('click', () => {
        toggle.checked = true;
        applyToggle();
      });
      row.appendChild(shown);
    } else {
      row.appendChild(
        this.editor(
          field,
          current,
          (next) => {
            const body = structuredClone(elementBody(getAt(this.theme, node.json)));
            fieldSet(body, field.key, next);
            this.commitElementBody(node, body);
          },
          {
            key: `field:${this.scope}:${node.json.join('.')}:${field.key}`,
            label: `${node.label} › ${field.label}`,
            // The font features/axes pickers list what the element's family
            // actually has; the body carries the family.
            element: bodyValue,
          },
        ),
      );
    }

    row.appendChild(toggle);
    return row;
  }

  /**
   * Write an element's Set body — or flip the element back to Inherit when
   * the write leaves nothing set, the reverse of checking the first field
   * on an Inherit element. Root elements never flip: they have no Inherit.
   */
  commitElementBody(node, body) {
    if (!node.root && bodyIsEmpty(node.kind, body)) {
      this.setElementState(node, 'Inherit');
      return;
    }
    this.edit(node.json, node.root ? body : { Set: body });
  }

  /** The body a new `Set` starts from: the edited layer's own body if the
   *  element is already Set there, else — patch scope only — the document
   *  layer's, else an empty one. */
  bodySeed(node) {
    const own = elementBody(getAt(this.theme, node.json));
    if (own && typeof own === 'object') return own;
    if (this.scope !== 'document') {
      const base = elementBody(getAt(this.documentTheme, node.json));
      if (base && typeof base === 'object') return base;
    }
    return emptyElement(node.kind);
  }

  /** The value a field inherits: the nearest Set ancestor's value in the
   *  nearest layer, else the concrete defaults. */
  resolveField(node, field) {
    for (const layer of this.layers()) {
      for (const ancestor of node.chain) {
        const target = this.byPath.get(ancestor);
        if (!target) continue;
        const value = getAt(layer, target.json);
        if (elementState(value) !== 'Set') continue;
        const stored = fieldGet(elementBody(value), field.key);
        if (!fieldIsUnset(field, stored)) return { value: stored, source: ancestor };
      }
    }
    const fallback = fieldGet(CONCRETE[node.kind], field.key);
    return { value: fallback, source: 'built-in defaults' };
  }

  /** Scalar nodes (lengths, margins, enums, palette colors, geom values). */
  fillScalar(body, node) {
    const value = getAt(this.theme, node.json);
    const scalar = node.scalar;

    // AxisTheme fields are Option<> with a cascade, and a scalar marked
    // `nullable` is an Option<> too (a table cell's padding). Every other
    // scalar here is concrete — including geom colors, whose null means
    // "none", not "inherit". In patch scope an absent key (undefined) also
    // means "inherit — from the document layer", and gets the same treatment.
    const optional =
      node.path.startsWith('axis.') ||
      scalar.nullable === true ||
      (this.scope !== 'document' && value === undefined);
    if (optional) {
      // AxisTheme Length fields are Option<> — the same override pattern as
      // element fields.
      const row = el('div', 'field');
      row.appendChild(el('label', '', 'Value'));
      if (value == null) {
        row.classList.add('inheriting');
        const inherited = this.resolveScalar(node);
        row.appendChild(el('span', 'inherited', summarize(inherited.value)));
      } else {
        row.appendChild(
          this.editor(scalar, value, (next) => this.edit(node.json, next), {
            key: `scalar:${this.scope}:${node.json.join('.')}`,
            label: node.label,
          }),
        );
      }
      const toggle = el('input', 'override');
      toggle.type = 'checkbox';
      toggle.checked = value != null;
      toggle.title = toggle.checked ? 'Clear (inherit)' : 'Override';
      toggle.addEventListener('change', () =>
        this.edit(
          node.json,
          toggle.checked ? (this.resolveScalar(node).value ?? defaultFor(scalar, null)) : null,
        ),
      );
      row.appendChild(toggle);
      body.appendChild(row);
      return;
    }

    body.appendChild(
      this.editor(scalar, value, (next) => this.edit(node.json, next), {
        key: `scalar:${this.scope}:${node.json.join('.')}`,
        label: node.label,
      }),
    );
  }

  /** A scalar child of a 'flat' group: label and editor on one row, no
   *  folding. Geom values are all concrete, so there is no override box.
   *  In patch scope an absent key shows the document layer's value; the
   *  first edit materializes it into the override. */
  flatRow(node) {
    let value = getAt(this.theme, node.json);
    if (this.scope !== 'document' && value === undefined) {
      value = getAt(this.documentTheme, node.json);
    }
    const row = el('div', 'field');
    row.appendChild(el('label', '', node.label));
    row.appendChild(
      this.editor(node.scalar, value, (next) => this.edit(node.json, next), {
        key: `scalar:${this.scope}:${node.json.join('.')}`,
        label: node.label,
      }),
    );
    return row;
  }

  /** The value an optional scalar inherits, walking its chain through the
   *  layers. */
  resolveScalar(node) {
    for (const layer of this.layers()) {
      for (const ancestor of node.chain) {
        const target = this.byPath.get(ancestor);
        const value = target && getAt(layer, target.json);
        if (value != null) return { value, source: ancestor };
      }
    }
    // Patch scope only: a scalar with no chain ancestors still has the
    // document's own value to inherit (e.g. margin).
    if (this.scope !== 'document') {
      const value = getAt(this.documentTheme, node.json);
      if (value != null) return { value, source: 'document' };
    }
    return { value: null, source: null };
  }

  /**
   * The markdown stylesheet: one row per selector, like the palette's named
   * colors — a chip stating how many fields the delta sets, opening the
   * picker that edits them, plus an add row. Selectors live in the document
   * rather than the schema, so the rows are rendered here directly.
   */
  fillRichText(body, node) {
    const entries = getAt(this.theme, node.json)?.entries ?? {};
    const query = this.filter.value.trim();
    const names = Object.keys(entries)
      .sort((a, b) => a.localeCompare(b))
      .filter((name) => !query || fuzzyMatch(name, query));

    for (const name of names) {
      const delta = entries[name] ?? {};
      const setCount = Object.keys(delta).filter(
        (key) => key !== 'skip_inherit' && delta[key] != null,
      ).length;

      const row = el('div', 'field');
      row.appendChild(el('label', '', name));
      // The chip states only how much the delta sets; the fields themselves
      // edit in the picker it opens.
      const key = richTextChipKey(this.scope, name);
      const chip = el('button', 'color-chip len-chip');
      chip.type = 'button';
      chip._ctl = {
        kind: 'richtext',
        value: delta,
        commit: (next) => this.edit([...node.json, 'entries', name], next),
        nullable: false,
        label: `Rich text › ${name}`,
      };
      chip.dataset.colorKey = key;
      const sum = el(
        'span',
        'color-sum',
        setCount === 0 ? '—' : `${setCount} set`,
      );
      if (setCount === 0) sum.classList.add('empty');
      chip.appendChild(sum);
      chip.addEventListener('click', () => {
        if (this.picker?.key === key) this.closePicker();
        else this.openPicker(chip);
      });
      row.appendChild(chip);
      const remove = el('button', 'tnamed-remove', '×');
      remove.type = 'button';
      remove.title = `Remove the “${name}” selector`;
      remove.addEventListener('click', () => {
        if (this.picker?.key === key) this.closePicker();
        this.edit([...node.json, 'entries', name], undefined);
      });
      row.appendChild(remove);
      body.appendChild(row);
    }

    if (names.length === 0) {
      body.appendChild(
        el('p', 'tnode-inherits', query ? 'No selectors match the filter.' : 'The sheet is empty.'),
      );
    }

    // Add row: a name input plus a button. The new selector starts as an
    // empty delta — serde's `default` reads `{}` as "all fields unset" —
    // and its picker opens on the fresh chip.
    // A form, so Enter in the field submits natively.
    const addRow = el('form', 'tsel-add');
    const input = el('input');
    input.type = 'text';
    input.placeholder = 'New selector name…';
    const add = el('button', '', 'Add');
    add.type = 'submit';
    const create = () => {
      // The edit re-renders, and render() defers while this input holds
      // focus — which would hide the new entry until focus wandered.
      input.blur();
      const name = input.value.trim();
      if (name === '') return;
      const current = getAt(this.theme, node.json)?.entries ?? {};
      if (!(name in current)) {
        this.edit([...node.json, 'entries'], { ...current, [name]: {} });
      }
      const chip = this.tree.querySelector(
        `[data-color-key="${CSS.escape(richTextChipKey(this.scope, name))}"]`,
      );
      if (chip) this.openPicker(chip);
    };
    addRow.addEventListener('submit', (event) => {
      event.preventDefault();
      create();
    });
    // Explicit too: preventDefault keeps the form's implicit submit
    // from doubling the commit.
    input.addEventListener('keydown', (event) => {
      if (event.key !== 'Enter') return;
      event.preventDefault();
      create();
    });
    addRow.appendChild(input);
    addRow.appendChild(add);
    body.appendChild(addRow);
  }

  /**
   * The legend variants as `[{name, value}]`, sorted. In patch scope the
   * document's entries show through and a null is a removal marker, same
   * as the named-color map.
   */
  variantEntries(node) {
    let entries = getAt(this.theme, node.json) ?? {};
    if (this.scope !== 'document') {
      const merged = { ...(getAt(this.documentTheme, node.json) ?? {}), ...entries };
      for (const [name, value] of Object.entries(merged)) {
        if (value == null) delete merged[name];
      }
      entries = merged;
    }
    return Object.keys(entries)
      .sort((a, b) => a.localeCompare(b))
      .map((name) => ({ name, value: entries[name] }));
  }

  /**
   * The legend variants: one row per entry, each a chip opening the
   * variant's fields in the picker (see lvariantPickerBody), plus the add
   * row at the bottom — the same shape as the rich-text selectors. Entry
   * names live in the document rather than the schema.
   */
  fillLVariants(body, node) {
    const entries = this.variantEntries(node);
    for (const { name, value } of entries) {
      const row = el('div', 'field');
      row.appendChild(el('label', '', name));
      const key = `lvariant:${this.scope}:${name}`;
      const chip = el('button', 'color-chip len-chip');
      chip.type = 'button';
      chip._ctl = {
        kind: 'lvariant',
        value: value ?? {},
        commit: (next) => this.edit([...node.json, name], next),
        nullable: false,
        label: `Legend variants › ${name}`,
        // The subtree editors commit against absolute JSON paths rather
        // than the picker's trail, so the frame needs the variant's root.
        json: [...node.json, name],
        name,
      };
      chip.dataset.colorKey = key;
      const setCount = Object.keys(value ?? {}).filter((k) => value[k] != null).length;
      const sum = el('span', 'color-sum', setCount === 0 ? '—' : `${setCount} set`);
      if (setCount === 0) sum.classList.add('empty');
      chip.appendChild(sum);
      chip.addEventListener('click', () => {
        if (this.picker?.key === key) this.closePicker();
        else this.openPicker(chip);
      });
      row.appendChild(chip);
      const remove = el('button', 'tnamed-remove', '×');
      remove.type = 'button';
      remove.title = `Remove the “${name}” variant`;
      remove.addEventListener('click', () => {
        if (this.picker?.key === key) this.closePicker();
        // Patch scope writes the null removal marker. Document scope
        // deletes the key — except the last one: the wire type has no
        // serde default for the map, so an empty object must remain.
        const rest = Object.keys(getAt(this.theme, node.json) ?? {}).filter(
          (k) => k !== name,
        );
        if (this.scope === 'document' && rest.length === 0) this.edit(node.json, {});
        else this.edit([...node.json, name], this.scope === 'document' ? undefined : null);
      });
      row.appendChild(remove);
      body.appendChild(row);
    }

    if (entries.length === 0) {
      body.appendChild(el('p', 'tnode-inherits', 'No variants yet.'));
    }

    // Add row: a name input plus a button. Document scope seeds the
    // variant as a copy of the base legend — the thing it replaces. Patch
    // scope seeds an empty part, which the merger applies over the base
    // legend in the same way. The fresh variant's picker opens on its chip.
    // A form, so Enter in the field submits natively.
    const addRow = el('form', 'tsel-add');
    const input = el('input');
    input.type = 'text';
    input.placeholder = 'New variant name…';
    const add = el('button', '', 'Add');
    add.type = 'submit';
    const create = () => {
      // The edit re-renders, and render() defers while this input holds
      // focus — which would hide the new entry until focus wandered.
      input.blur();
      const name = input.value.trim();
      if (name === '' || name in (getAt(this.theme, node.json) ?? {})) return;
      const seed =
        this.scope === 'document'
          ? (structuredClone(getAt(this.theme, ['plot', 'legend'])) ?? {})
          : {};
      this.edit([...node.json, name], seed);
      const chip = this.tree.querySelector(
        `[data-color-key="${CSS.escape(`lvariant:${this.scope}:${name}`)}"]`,
      );
      if (chip) this.openPicker(chip);
    };
    addRow.addEventListener('submit', (event) => {
      event.preventDefault();
      create();
    });
    // Explicit too: preventDefault keeps the form's implicit submit
    // from doubling the commit.
    input.addEventListener('keydown', (event) => {
      if (event.key !== 'Enter') return;
      event.preventDefault();
      create();
    });
    addRow.appendChild(input);
    addRow.appendChild(add);
    body.appendChild(addRow);
  }

  /**
   * One variant's frame in the picker: the full LegendTheme field set the
   * base legend shows, rendered as a tree of the same nodes. Those editors
   * commit against their absolute JSON paths (not the picker's trail), so
   * an edit re-renders the tree and the picker rebuilds on the fresh chip.
   */
  lvariantPickerBody(box, ctl) {
    const make = (desc) => ({ children: [], chain: [], ...desc });
    const children = this.legendFields(make, `legend.variants.${ctl.name}`, ctl.json);
    for (const child of children) {
      const rendered = this.renderNode(child, '', 0);
      if (rendered) box.appendChild(rendered);
    }
  }

  /**
   * The palette's named colors: one row per entry, plus an add row. Entry
   * names live in the document rather than the schema, like the rich-text
   * selectors. In patch scope the document's entries show through and an
   * edit materializes the palette into the override; a removal there writes
   * `null`, the part's spelling for dropping an entry where it lands.
   */
  fillNamed(body, node) {
    const query = this.filter.value.trim();
    let entries = getAt(this.theme, node.json) ?? {};
    if (this.scope !== 'document') {
      const merged = { ...(getAt(this.documentTheme, node.json) ?? {}), ...entries };
      for (const [name, value] of Object.entries(merged)) {
        if (value == null) delete merged[name];
      }
      entries = merged;
    }
    const names = Object.keys(entries)
      .sort((a, b) => a.localeCompare(b))
      .filter((name) => !query || fuzzyMatch(name, query));

    for (const name of names) {
      const row = el('div', 'field');
      row.appendChild(el('label', '', name));
      row.appendChild(
        this.editor(
          { type: 'color' },
          entries[name],
          (next) => this.edit([...node.json, name], next),
          { key: `named:${this.scope}:${name}`, label: `Named colors › ${name}` },
        ),
      );
      const remove = el('button', 'tnamed-remove', '×');
      remove.type = 'button';
      remove.title = `Remove the “${name}” color`;
      remove.addEventListener('click', () => {
        // As with the variants: the last removal leaves an empty object,
        // since the wire type has no serde default for the map.
        const rest = Object.keys(getAt(this.theme, node.json) ?? {}).filter(
          (k) => k !== name,
        );
        if (this.scope === 'document' && rest.length === 0) this.edit(node.json, {});
        else this.edit([...node.json, name], this.scope === 'document' ? undefined : null);
      });
      row.appendChild(remove);
      body.appendChild(row);
    }

    if (names.length === 0) {
      body.appendChild(
        el(
          'p',
          'tnode-inherits',
          query ? 'No named colors match the filter.' : 'No named colors yet.',
        ),
      );
    }

    // Add row: a name input plus a button. The new entry starts as the
    // accent anchor — a name on its own is never the point.
    // A form, so Enter in the field submits natively.
    const addRow = el('form', 'tsel-add');
    const input = el('input');
    input.type = 'text';
    input.placeholder = 'New color name…';
    const add = el('button', '', 'Add');
    add.type = 'submit';
    const create = () => {
      // The edit re-renders, and render() defers while this input holds
      // focus — which would hide the new entry until focus wandered.
      input.blur();
      const name = input.value.trim();
      if (name === '' || name in entries) return;
      this.edit([...node.json, name], 'Accent');
    };
    addRow.addEventListener('submit', (event) => {
      event.preventDefault();
      create();
    });
    // Explicit too: preventDefault keeps the form's implicit submit
    // from doubling the commit.
    input.addEventListener('keydown', (event) => {
      if (event.key !== 'Enter') return;
      event.preventDefault();
      create();
    });
    addRow.appendChild(input);
    addRow.appendChild(add);
    body.appendChild(addRow);
  }

  /**
   * One scale default sequence (`scales.<kind>.{discrete,continuous}`): a
   * list of entries edited whole, or "no opinion" when unset — the scale
   * then falls back to its own ramps. Clearing returns to that state (or,
   * in patch scope, to whatever the document layer holds).
   */
  fillSequence(body, node) {
    // The sequence as it stands now. Commits re-read it rather than copy
    // `value`: render() is deferred while focus stays in the tree, so
    // tabbing from one entry's editor to the next commits against rows
    // drawn before the first commit — a captured array would write the
    // earlier entry's old value back.
    const current = () => {
      let seq = getAt(this.theme, node.json);
      if (seq === undefined && this.scope !== 'document') {
        seq = getAt(this.documentTheme, node.json);
      }
      return seq;
    };
    const live = () => {
      const seq = current();
      return Array.isArray(seq) ? seq : [];
    };
    const value = current();

    if (value == null) {
      body.appendChild(
        el('p', 'tnode-inherits', 'No default — the scale falls back to its own ramps.'),
      );
      const setRow = el('div', 'tsel-add');
      const set = el('button', '', 'Set a sequence');
      set.type = 'button';
      set.addEventListener('click', () => this.edit(node.json, [node.seed]));
      setRow.appendChild(set);
      body.appendChild(setRow);
      return;
    }

    value.forEach((entry, i) => {
      const row = el('div', 'field tseq');
      row.appendChild(el('label', '', `${i + 1}`));
      row.appendChild(
        this.editor(
          node.entry,
          entry,
          (next) => {
            const updated = [...live()];
            updated[i] = next;
            this.edit(node.json, updated);
          },
          {
            key: `seq:${this.scope}:${node.json.join('.')}:${i}`,
            label: `${node.label} › ${i + 1}`,
          },
        ),
      );
      const remove = el('button', 'tnamed-remove', '×');
      remove.type = 'button';
      remove.title = 'Remove this entry';
      remove.addEventListener('click', () =>
        this.edit(
          node.json,
          live().filter((_, j) => j !== i),
        ),
      );
      row.appendChild(remove);
      body.appendChild(row);
    });

    const addRow = el('div', 'tsel-add');
    const add = el('button', '', 'Add entry');
    add.type = 'button';
    add.addEventListener('click', () => this.edit(node.json, [...live(), node.seed]));
    addRow.appendChild(add);
    const clear = el('button', 'tsel-remove', 'Clear');
    clear.type = 'button';
    clear.title =
      this.scope === 'document'
        ? 'Back to no opinion — the scale falls back to its own ramps'
        : 'Back to inheriting the document’s sequence';
    clear.addEventListener('click', () =>
      this.edit(node.json, this.scope === 'document' ? null : undefined),
    );
    addRow.appendChild(clear);
    body.appendChild(addRow);
  }

  /**
   * The selector's fields, listed in the picker. Each row carries its
   * set/unset toggle — a delta field plays no part until set. Simple types
   * edit inline; colors and the dash pattern drill in instead, since their
   * editors are the chips this very popover belongs to.
   */
  richTextPickerBody(box, delta) {
    for (const field of RICH_TEXT_FIELDS) {
      box.appendChild(this.richPickerRow(field, delta));
    }
  }

  /**
   * One StyleDelta field row in the selector's picker: the field's editor
   * (or a drill-in for the chip-edited types), then the set/unset toggle.
   * Commits rewrite the whole delta through the chip's commit, so the
   * picker's rebuild brings every row back to current state.
   */
  richPickerRow(field, delta) {
    const value = delta[field.key];
    const set = value != null;
    const commitDelta = (next) => this.pickerCommit({ ...delta, [field.key]: next });

    const row = el('div', 'tpick-row tpick-field');
    row.appendChild(el('label', '', field.label));

    // The chip-edited types — colors, dashes, lengths — drill in, exactly
    // as they open a picker in the element UI. `units` arms a length frame
    // with its unit tabs.
    const drill = {
      color: {},
      linetype: {},
      richlength: { units: RICH_LENGTH_UNITS },
      lineheight: { units: LINE_HEIGHT_UNITS },
      richmargin: {},
      features: {},
      filter: {},
    }[field.type];

    if (!set) {
      row.appendChild(el('span', 'inherited', 'unset'));
    } else if (drill) {
      const open = el('button', 'tpick-chip');
      open.type = 'button';
      if (field.type === 'color') open.appendChild(swatchEl(value, this.palette()));
      if (field.type === 'linetype') open.appendChild(dashPreviewEl(value));
      open.appendChild(el('span', 'color-sum', summarize(value) || '—'));
      open.appendChild(el('span', 'tpick-chevron', '›'));
      open.addEventListener('click', () =>
        this.pickerDrill(field.label, [field.key], field.type, drill.units),
      );
      row.appendChild(open);
    } else if (field.type === 'number') {
      // No slider here: it commits mid-drag, and a commit rebuilds the
      // picker — which would end the gesture on the first step.
      row.appendChild(numberEditor(value, commitDelta));
    } else if (field.key === 'family') {
      const input = el('input');
      input.type = 'text';
      input.value = value;
      input.addEventListener('change', () => commitDelta(input.value));
      fontSuggestions(input);
      row.appendChild(input);
    } else {
      // no-chip: the chip-edited types were handled above; the rest are
      // plain inputs that never open a picker of their own.
      row.appendChild(this.editor(field, value, commitDelta));
    }

    const toggle = el('input', 'override');
    toggle.type = 'checkbox';
    toggle.checked = set;
    toggle.title = set ? 'Clear this field' : 'Set this field';
    toggle.addEventListener('change', () =>
      commitDelta(toggle.checked ? defaultFor(field, null) : null),
    );
    row.appendChild(toggle);
    return row;
  }

  /**
   * A rich length's drill frame: the unit as tabs — pt, × the parent's size,
   * em, rem; ×size for a line height — switching carries the number across,
   * then the number. The length picker's frame, minus the anchored form a
   * LengthSpec doesn't have.
   */
  richLengthPickerBody(box, value, units) {
    const current = value != null && typeof value === 'object' ? value : { [units[0][0]]: 0 };
    const found = units.find(([name]) => name in current) ?? units[0];
    const kind = found[0];
    const factor = current[kind] ?? 0;

    const tabs = el('div', 'tpick-tabs');
    for (const [id, label] of units) {
      const tab = el('button', '', label);
      tab.type = 'button';
      tab.setAttribute('aria-selected', String(kind === id));
      tab.addEventListener('click', () => {
        if (id !== kind) this.pickerCommit({ [id]: factor });
      });
      tabs.appendChild(tab);
    }
    box.appendChild(tabs);

    const row = el('div', 'tpick-row');
    row.appendChild(el('label', '', 'Size'));
    const number = el('input');
    number.type = 'number';
    number.step = '0.1';
    number.value = String(factor);
    number.addEventListener('change', () => {
      const v = Number(number.value);
      if (!Number.isFinite(v)) return;
      this.pickerCommit({ [kind]: v });
    });
    row.appendChild(number);
    box.appendChild(row);
  }

  /**
   * A rich margin's drill frame: one row per side, each drilling into a
   * rich-length frame — the margin editor's four length chips, stacked.
   */
  richMarginPickerBody(box, value) {
    const margin = value ?? {};
    // Each frame's lens is relative to the frame above it — a side's is
    // just its own key within the margin.
    for (const side of ['top', 'right', 'bottom', 'left']) {
      const row = el('button', 'tpick-chip');
      row.type = 'button';
      row.appendChild(el('label', '', side));
      row.appendChild(el('span', 'color-sum', summarize(margin[side])));
      row.appendChild(el('span', 'tpick-chevron', '›'));
      row.addEventListener('click', () =>
        this.pickerDrill(side, [side], 'richlength', RICH_LENGTH_UNITS),
      );
      box.appendChild(row);
    }
  }

  // ─── Editors ────────────────────────────────────────────────────────────

  /**
   * The palette as the color editors see it: the three anchors plus the
   * named map, in patch scope merged over the document layer (a `null`
   * there is the override's spelling for a removed entry). Resolution —
   * chips, swatch grids — always happens against this view.
   */
  palette() {
    const anchors = {};
    for (const name of ['paper', 'ink', 'accent']) {
      let value = getAt(this.theme, ['palette', name]);
      if (value === undefined && this.scope !== 'document') {
        value = getAt(this.documentTheme, ['palette', name]);
      }
      if (value != null && 'components' in value) {
        anchors[name[0].toUpperCase() + name.slice(1)] = value;
      }
    }
    let named = getAt(this.theme, ['palette', 'named']) ?? {};
    if (this.scope !== 'document') {
      const merged = { ...(getAt(this.documentTheme, ['palette', 'named']) ?? {}), ...named };
      for (const [name, value] of Object.entries(merged)) {
        if (value == null) delete merged[name];
      }
      named = merged;
    }
    return { anchors, named };
  }

  /**
   * A color field's whole inline presence: a chip showing the resolved
   * color and a summary, opening the picker on click. The chip carries its
   * control (`_ctl`) so the picker can re-bind to the fresh chip after a
   * commit's re-render, and `opts.key` finds it again in the new tree.
   */
  colorEditor(value, commit, nullable, opts = {}) {
    const chip = el('button', 'color-chip');
    chip.type = 'button';
    chip._ctl = { kind: 'color', value, commit, nullable, label: opts.label ?? 'Color' };
    if (opts.key) chip.dataset.colorKey = opts.key;
    chip.appendChild(swatchEl(value, this.palette()));
    chip.appendChild(el('span', 'color-sum', summarize(value)));
    chip.addEventListener('click', () => {
      if (this.picker?.key === opts.key) this.closePicker();
      else this.openPicker(chip);
    });
    return chip;
  }

  /**
   * Open the picker on a chip. The picker is one absolutely-positioned
   * element appended to the panel — outside the tree, so an edit's
   * re-render never destroys it mid-gesture — anchored just under the
   * chip's opening position. `this.picker` holds only serializable state
   * (which chip, the drill-in trail); the value and commit closure are
   * re-read from the chip on every rebuild.
   */
  openPicker(chip) {
    if (!chip._ctl || !chip.dataset.colorKey) return;
    // A chip drawn inside the picker's own frame — a legend variant's
    // fields — opens nested: the frame it came from is kept as `parent`,
    // both to find the chip again (filling the picker removes it from
    // the DOM; see pickerChip) and to step back to.
    const parent = this.picker && this.pickerEl?.contains(chip) ? this.picker : null;
    // `view` is the frame shown when it isn't dictated by the value —
    // 'base' shows the palette grid under a mix so the blend can be
    // replaced without collapsing it first; 'auto' follows the value.
    this.picker = { key: chip.dataset.colorKey, trail: [], view: 'auto' };
    if (parent) {
      this.picker.parent = parent;
      // Same side as the frame it replaces, so the popover stays put.
      this.picker.side = parent.side;
    }
    if (!this.pickerEl) {
      this.pickerEl = el('div', 'tpick');
      this.root.appendChild(this.pickerEl);
    }
    this.buildPicker();
  }

  /**
   * Place the picker against its chip: below it, flipping above when the
   * space below runs out, clamped to the panel's visible band either way —
   * the panel clips what overflows it, and a popover pushed past its edge
   * is unrecoverable. Called after every build, since a frame change can
   * change the height, and on tree scroll, where a chip that has left the
   * visible band closes the picker.
   */
  positionPicker() {
    if (!this.picker || !this.pickerEl) return;
    const chip = this.pickerAnchor();
    if (!chip) return;
    const rect = chip.getBoundingClientRect();
    const host = this.root.getBoundingClientRect();
    if (rect.bottom < host.top || rect.top > host.bottom) {
      this.closePicker();
      return;
    }
    const height = this.pickerEl.offsetHeight;
    const margin = 8;
    const below = rect.bottom - host.top + 4;
    const above = rect.top - host.top - height - 4;
    const maxTop = host.height - margin - height;
    // The side is chosen once, when the picker opens, and sticks across
    // frames — re-deriving it from a drilled frame's height would let the
    // popover jump sides under the cursor. Only the clamp keeps applying.
    if (!this.picker.side) {
      this.picker.side = below <= maxTop ? 'below' : above >= margin ? 'above' : 'clamp';
    }
    const top =
      this.picker.side === 'below'
        ? Math.min(below, Math.max(margin, maxTop))
        : this.picker.side === 'above'
          ? Math.max(margin, Math.min(above, maxTop))
          : Math.max(margin, maxTop);
    this.pickerEl.style.top = `${top}px`;
  }

  /** Close the picker, if open. */
  closePicker() {
    this.picker = null;
    this.pickerEl?.remove();
    this.pickerEl = null;
  }

  /** The chip the picker is bound to, or null when a re-render removed it.
   *  Searched panel-wide: theme chips live in the tree, the label colour's
   *  "A" in the format bar. */
  pickerChip() {
    if (!this.picker) return null;
    const selector = `[data-color-key="${CSS.escape(this.picker.key)}"]`;
    const chip = this.root.querySelector(selector);
    if (chip || !this.picker.parent) return chip;
    // A nested picker's chip lived in the frame this one replaced. That
    // frame is rebuilt off-screen from its own (tree) chip, so the
    // returned chip carries a value and commit built on current theme
    // JSON, as a tree chip after a re-render does.
    const host = this.root.querySelector(
      `[data-color-key="${CSS.escape(this.picker.parent.key)}"]`,
    );
    if (host?._ctl?.kind !== 'lvariant') return null;
    const scratch = el('div');
    this.lvariantPickerBody(scratch, host._ctl);
    return scratch.querySelector(selector);
  }

  /** The on-screen element the picker is placed against: its chip, or
   *  for a nested picker the tree chip of the outermost frame, since the
   *  nested chip is not on screen. */
  pickerAnchor() {
    let picker = this.picker;
    while (picker?.parent) picker = picker.parent;
    if (picker === this.picker) return this.pickerChip();
    return this.root.querySelector(`[data-color-key="${CSS.escape(picker.key)}"]`);
  }

  /**
   * Rebuild the picker's contents from the fresh chip. Called after every
   * commit — an edit re-renders the tree, replacing the chip, and the new
   * chip's control holds the updated value and a commit closure built on
   * current theme JSON. A chip that vanished (the element flipped back to
   * Inherit, the filter hid it) closes the picker.
   */
  refreshPicker() {
    if (!this.picker) return;
    const chip = this.pickerChip();
    if (!chip) {
      this.closePicker();
      return;
    }
    this.buildPicker();
  }

  /** refreshPicker for an edit, deferred while a text field inside the
   *  picker holds focus — the rebuild would replace the field being
   *  typed into, as a tree rebuild would (see render()). The picker's
   *  focusout listener pays the debt once focus leaves. */
  refreshPickerAfterEdit() {
    if (!this.picker) return;
    const active = document.activeElement;
    if (
      active &&
      this.pickerEl?.contains(active) &&
      active.matches('input:not([type=checkbox]), textarea')
    ) {
      this.pickerPending = true;
      return;
    }
    this.pickerPending = false;
    this.refreshPicker();
  }

  /**
   * Commit a new value for the frame the picker currently shows: replace
   * the trail's target inside the chip's root value and hand the whole
   * root to the chip's commit. The edit re-renders; refreshPicker then
   * rebuilds the picker on the fresh chip.
   */
  pickerCommit(next) {
    const chip = this.pickerChip();
    if (!chip) {
      this.closePicker();
      return;
    }
    this.picker.view = 'auto';
    chip._ctl.commit(trailSet(chip._ctl.value, this.picker.trail, next));
    this.refreshPicker();
  }

  /**
   * Drill into a nested value: a color's endpoint, or a rich-text field
   * whose editor is itself a chip. `editor` names the frame's body when
   * the value's own shape doesn't decide it (a rich field's color is a
   * plain color, but its dash pattern needs the linetype frame).
   */
  pickerDrill(label, lens, editor, units, options) {
    this.picker.trail.push({
      label,
      lens,
      ...(editor ? { editor } : {}),
      ...(units ? { units } : {}),
      ...(options ? { options } : {}),
    });
    this.picker.view = 'auto';
    this.buildPicker();
    // The new frame replaces the old one's contents; keeping the scroll
    // offset would land a short frame's blank tail under the cursor.
    if (this.pickerEl) this.pickerEl.scrollTop = 0;
  }

  /** The drill-trail frame that most recently named an editor, if any. */
  pickerDrilledFrame() {
    return [...this.picker.trail].reverse().find((frame) => frame.editor);
  }

  /**
   * (Re)build the picker's DOM — header with breadcrumb, then the current
   * frame's controls — and place it against its chip. Colors only ever
   * show one level at a time: a nested color is a chip that drills in,
   * which is what keeps a mix of mixes of mixes from nesting without bound.
   */
  buildPicker() {
    this.fillPicker();
    this.positionPicker();
  }

  /** The picker's DOM, without its placement (see buildPicker). */
  fillPicker() {
    const chip = this.pickerChip();
    if (!chip) return;
    const { value, nullable, label, kind: editorKind } = chip._ctl;
    const palette = this.palette();
    const frameValue = trailGet(value, this.picker.trail);
    const box = this.pickerEl;
    box.textContent = '';

    const head = el('div', 'tpick-head');
    if (this.picker.trail.length > 0 || this.picker.parent) {
      const back = el('button', 'tpick-back', '‹');
      back.type = 'button';
      back.title =
        this.picker.trail.length > 0 ? 'Back to the enclosing color' : 'Back to the variant';
      back.addEventListener('click', () => {
        if (this.picker.trail.length > 0) {
          this.picker.trail.pop();
          this.picker.view = 'auto';
        } else {
          // The nested picker's first frame: step out to the one it opened from.
          this.picker = this.picker.parent;
        }
        this.buildPicker();
        if (this.pickerEl) this.pickerEl.scrollTop = 0;
      });
      head.appendChild(back);
    }
    const trail = this.picker.trail.map((frame) => frame.label);
    head.appendChild(el('span', 'tpick-title', [label, ...trail].join(' › ')));
    const drilledFrame = this.pickerDrilledFrame();
    const drilled = drilledFrame?.editor;
    const frameKind = drilled ?? editorKind;
    // A rich-text selector's root frame shows no preview — the title names
    // what is being edited; every other frame previews the value under edit.
    const preview =
      frameKind === 'linetype'
        ? dashPreviewEl(frameValue)
        : frameKind === 'color'
          ? swatchEl(frameValue, palette)
          : frameKind === 'features' || frameKind === 'variations'
            ? el(
                'span',
                'tpick-len',
                tagListSummary(Array.isArray(frameValue) ? frameValue : []) || '—',
              )
            : frameKind === 'labelcolor'
              ? cssSwatchEl(paletteSpellingHex(frameValue, palette) ?? frameValue)
              : frameKind === 'sides'
                ? el('span', 'tpick-len', sidesSummary(frameValue) || '—')
              : frameKind === 'side'
                ? el('span', 'tpick-len', sideSummary(frameValue) || 'inherit')
                : frameKind === 'richtext' || frameKind === 'lvariant'
                  ? null
                  : el('span', 'tpick-len', summarize(frameValue));
    if (preview) head.appendChild(preview);
    const close = el('button', 'tpick-close', '×');
    close.type = 'button';
    close.title = 'Close';
    close.addEventListener('click', () => this.closePicker());
    head.appendChild(close);
    box.appendChild(head);

    // A drill frame names its own editor, whichever chip kind it hangs
    // under — a filter's length, a selector's margin side, a dash pattern.
    if (drilled === 'linetype') {
      this.linetypePickerBody(box, frameValue);
      return;
    }
    if (drilled === 'length') {
      this.lengthPickerBody(box, frameValue);
      return;
    }
    if (drilled === 'richlength' || drilled === 'lineheight') {
      this.richLengthPickerBody(box, frameValue, drilledFrame.units);
      return;
    }
    if (drilled === 'richmargin') {
      this.richMarginPickerBody(box, frameValue);
      return;
    }
    if (drilled === 'features') {
      // Rich text drills here; the family context is the delta's own
      // family, falling back to the common set when it has none.
      const delta = chip._ctl.value ?? {};
      const element = { font: { family: delta.family ? [{ Named: delta.family }] : null } };
      this.featuresPickerBody(box, frameValue, element, { emptyClears: true });
      return;
    }
    if (drilled === 'side') {
      this.sidePickerBody(box, frameValue);
      return;
    }
    if (drilled === 'enum') {
      this.enumPickerBody(box, frameValue, drilledFrame.options ?? []);
      return;
    }
    if (drilled === 'filter') {
      this.filterPickerBody(box, frameValue, { innerGlowNote: editorKind === 'richtext' });
      return;
    }
    // A drilled color names 'color' too, but falls through: its frames are
    // the color picker's own, shared by every chip kind.

    if (editorKind === 'linetype') {
      this.linetypePickerBody(box, frameValue);
      return;
    }

    if (editorKind === 'length') {
      this.lengthPickerBody(box, frameValue);
      return;
    }

    if (editorKind === 'pt') {
      this.ptPickerBody(box, frameValue, chip._ctl.range);
      return;
    }

    if (editorKind === 'features') {
      this.featuresPickerBody(box, frameValue, chip._ctl.element);
      return;
    }

    if (editorKind === 'variations') {
      this.variationsPickerBody(box, frameValue, chip._ctl.element);
      return;
    }

    // `!drilled`: a side's Width/Color/Dash rows drill into length, color
    // and linetype frames under the same chip.
    if (editorKind === 'sides' && !drilled) {
      this.sidesPickerBody(box, frameValue);
      return;
    }

    if (editorKind === 'filter' && !drilled) {
      this.filterPickerBody(box, frameValue);
      return;
    }

    if (editorKind === 'richtext' && !drilled) {
      this.richTextPickerBody(box, frameValue ?? {});
      return;
    }

    if (editorKind === 'lvariant' && !drilled) {
      this.lvariantPickerBody(box, chip._ctl);
      return;
    }

    if (editorKind === 'labelcolor' && !drilled) {
      this.labelColorPickerBody(box, frameValue, nullable);
      return;
    }

    // The frame shown: the value's own kind, unless the Color tab is
    // showing the palette under a blend or pair without replacing it yet.
    const kind =
      frameValue != null && typeof frameValue === 'object'
        ? 'Alpha' in frameValue
          ? 'alpha'
          : 'Mix' in frameValue
            ? 'mix'
            : 'Contrast' in frameValue
              ? 'contrast'
              : 'base'
        : 'base';
    const view = this.picker.view === 'auto' ? kind : this.picker.view;
    // Alpha is orthogonal to the three tabs — it wraps any of them — so
    // its frame has no strip; removal and drilling are its way around.
    if (view !== 'alpha') box.appendChild(this.pickerTabs(frameValue, kind, view));

    this.pickerBody(box, frameValue, nullable, palette, view);
  }

  /**
   * The mode strip: Color (palette, custom, opacity), Blend, Contrast.
   * The active tab follows the value's kind; the Color tab can also be
   * *chosen* under a blend or pair to replace it, which changes the view
   * but commits nothing.
   */
  pickerTabs(value, kind, view) {
    const tabs = el('div', 'tpick-tabs');
    for (const [id, label] of [
      ['base', 'Color'],
      ['mix', 'Blend'],
      ['contrast', 'Contrast'],
    ]) {
      const tab = el('button', '', label);
      tab.type = 'button';
      tab.setAttribute('aria-selected', String(view === id));
      tab.addEventListener('click', () => this.pickerTab(id, kind, value));
      tabs.appendChild(tab);
    }
    return tabs;
  }

  /**
   * Switch the picker's mode. Landing on the value's own kind or on Color
   * is a view change only; landing on Blend or Contrast when the value
   * isn't one wraps it, keeping the current color as an endpoint or
   * candidate — the same defaults the kind select used to commit.
   */
  pickerTab(id, kind, value) {
    if (id === kind || id === 'base') {
      this.picker.view = id;
      this.buildPicker();
      return;
    }
    if (id === 'mix') {
      this.pickerCommit({
        Mix: [value ?? 'Paper', value === 'Paper' ? 'Ink' : 'Paper', 0.5, 'Srgb'],
      });
    } else {
      this.pickerCommit({
        Contrast: [value ?? 'Ink', value === 'Ink' ? 'Paper' : 'Ink'],
      });
    }
  }

  /**
   * One frame's controls, in the mode `view` dictates: an alpha wrapper
   * shows its base as a drill-in chip plus a full-width opacity slider, a
   * blend its endpoints and fraction, a contrast pair its two candidates,
   * and the Color tab the palette grid, a custom picker, and opacity.
   */
  pickerBody(box, value, nullable, palette, view) {
    const commit = (next) => this.pickerCommit(next);

    if (view === 'alpha') {
      const [inner, alpha] = value.Alpha;
      box.appendChild(this.pickerChipRow('Base', inner, ['Alpha', 0], palette));
      box.appendChild(
        this.pickerSliderRow('Opacity', alpha, (a) =>
          commit(a >= 1 ? inner : { Alpha: [inner, a] }),
        ),
      );
      box.appendChild(
        this.pickerAction('Remove opacity', 'Back to the base color at full opacity', () =>
          commit(inner),
        ),
      );
      return;
    }

    if (view === 'mix') {
      const [a, b, t, space] = value.Mix;
      box.appendChild(this.pickerChipRow('From', a, ['Mix', 0], palette));
      box.appendChild(this.pickerChipRow('To', b, ['Mix', 1], palette));
      box.appendChild(
        this.pickerSliderRow('Blend', t, (next) => commit({ Mix: [a, b, next, space] })),
      );
      const spaceRow = el('div', 'tpick-row');
      spaceRow.appendChild(el('label', '', 'Space'));
      spaceRow.appendChild(
        enumEditor(['Srgb', 'Oklab'], space, (next) => commit({ Mix: [a, b, t, next] })),
      );
      box.appendChild(spaceRow);
      const resolved = rgbaOf(resolveColor(value, palette));
      if (resolved) {
        const hex = componentsToHex(resolved);
        box.appendChild(
          this.pickerAction(
            `Collapse to ${hex}`,
            'Replace the mix with the blended color, as a fixed value',
            () => commit({ Fixed: { components: hexToComponents(hex) } }),
          ),
        );
      }
      return;
    }

    if (view === 'contrast') {
      const [a, b] = value.Contrast;
      box.appendChild(
        el(
          'p',
          'tpick-note',
          'Whichever candidate contrasts more with what is behind it is drawn.',
        ),
      );
      box.appendChild(this.pickerChipRow('Candidate', a, ['Contrast', 0], palette));
      box.appendChild(this.pickerChipRow('Candidate', b, ['Contrast', 1], palette));
      box.appendChild(
        this.pickerAction('Keep the first candidate', 'Replace the pair with a single color', () =>
          commit(a),
        ),
      );
      return;
    }

    // Palette: anchors first, then the named colors. A click commits the
    // reference — 'Ink', { Named: 'brand' } — never the resolved value.
    const grid = el('div', 'tpick-swatches');
    const select = (spelling, swatch, title, chosen) => {
      const button = el('button', 'tpick-swatch');
      button.type = 'button';
      button.title = title;
      button.appendChild(swatch);
      if (chosen) button.classList.add('chosen');
      button.addEventListener('click', () => commit(spelling));
      grid.appendChild(button);
    };
    if (nullable) {
      const none = el('span', 'color-sw none');
      none.appendChild(el('span', 'color-sw-fill'));
      select(null, none, 'None', value == null);
    }
    for (const name of ['Paper', 'Ink', 'Accent']) {
      if (!palette.anchors[name]) continue;
      select(name, swatchEl(name, palette), name, value === name);
    }
    for (const name of Object.keys(palette.named).sort((a, b) => a.localeCompare(b))) {
      select(
        { Named: name },
        swatchEl({ Named: name }, palette),
        name,
        value != null && typeof value === 'object' && value.Named === name,
      );
    }
    box.appendChild(grid);

    // Custom: a native color well committing a Fixed value. The picker
    // popup owns the gesture, so commit on close ('change'); drag ticks
    // ('input') only preview, since a commit's re-render would end it.
    const resolved = rgbaOf(resolveColor(value, palette));
    const customRow = el('div', 'tpick-row');
    const well = el('input');
    well.type = 'color';
    well.value = resolved ? componentsToHex(resolved) : '#000000';
    const hex = el('span', 'tpick-hex', well.value);
    well.addEventListener('input', () => {
      hex.textContent = well.value;
    });
    well.addEventListener('change', () =>
      commit({ Fixed: { components: hexToComponents(well.value) } }),
    );
    customRow.appendChild(well);
    customRow.appendChild(hex);
    customRow.appendChild(el('span', 'tpick-note', 'Custom'));
    box.appendChild(customRow);

    // Opacity: a full-width slider that wraps the color in Alpha when
    // pulled below 1. (An existing Alpha wrapper shows its own frame
    // above, never this one.)
    if (value != null) {
      box.appendChild(
        this.pickerSliderRow('Opacity', 1, (a) =>
          commit(a >= 1 ? value : { Alpha: [value, a] }),
        ),
      );
    }
  }

  /**
   * A linetype field's chip: a drawn sample of the dash pattern plus its
   * "4 2" summary, opening the same popover the color chips use.
   */
  linetypeEditor(value, commit, opts = {}) {
    const chip = el('button', 'color-chip');
    chip.type = 'button';
    chip._ctl = { kind: 'linetype', value, commit, nullable: false, label: opts.label };
    if (opts.key) chip.dataset.colorKey = opts.key;
    chip.appendChild(dashPreviewEl(value));
    chip.appendChild(el('span', 'color-sum', linetypeSummary(value)));
    chip.addEventListener('click', () => {
      if (this.picker?.key === opts.key) this.closePicker();
      else this.openPicker(chip);
    });
    return chip;
  }

  /**
   * The linetype picker: presets drawn as line samples, then the custom
   * pattern as draw/gap units — a draw step is a dash of some length or a
   * marker (a registry shape name or a single glyph), always followed by
   * a gap. Units are the editing model because the wire format's
   * alternation means a lone step is never meaningful; a trailing odd
   * draw step gets paired with a zero gap on commit.
   */
  linetypePickerBody(box, value) {
    const steps = Array.isArray(value) ? value : [];
    const commit = (next) => this.pickerCommit(next);

    const stepEq = (a, b) =>
      ('Dash' in a && 'Dash' in b && a.Dash === b.Dash) ||
      ('Gap' in a && 'Gap' in b && a.Gap === b.Gap) ||
      ('Marker' in a && 'Marker' in b && a.Marker === b.Marker);
    const equal = (a, b) => a.length === b.length && a.every((step, i) => stepEq(step, b[i]));

    const grid = el('div', 'tpick-swatches tpick-dashes');
    for (const [label, presetSteps] of [
      ['Solid', []],
      ['Dashed', [{ Dash: 4 }, { Gap: 2 }]],
      ['Dotted', [{ Dash: 1 }, { Gap: 2 }]],
      ['Dot-dash', [{ Dash: 2 }, { Gap: 1 }, { Dash: 4 }, { Gap: 1 }]],
      ['Long dash', [{ Dash: 8 }, { Gap: 3 }]],
      ['Markers', [{ Marker: 'circle' }, { Gap: 2 }]],
    ]) {
      const button = el('button', 'tpick-swatch');
      button.type = 'button';
      button.title = label;
      button.appendChild(dashPreviewEl(presetSteps, 44));
      if (equal(steps, presetSteps)) button.classList.add('chosen');
      button.addEventListener('click', () => commit(presetSteps));
      grid.appendChild(button);
    }
    box.appendChild(grid);

    // The custom pattern, one row per draw/gap unit.
    const units = [];
    for (let i = 0; i < steps.length; i += 2) {
      units.push([steps[i] ?? { Dash: 0 }, steps[i + 1] ?? { Gap: 0 }]);
    }
    const commitUnits = (next) => commit(next.flatMap(([draw, gap]) => [draw, gap]));
    const shapeList = el('datalist');
    shapeList.id = 'tpick-marker-names';
    for (const name of MARKER_NAMES) {
      const option = el('option');
      option.value = name;
      shapeList.appendChild(option);
    }
    box.appendChild(shapeList);

    units.forEach(([draw, gap], i) => {
      const isMarker = 'Marker' in draw;
      const row = el('div', 'tpick-row');

      const kind = el('select', 'unit');
      for (const [id, label] of [
        ['dash', 'Dash'],
        ['marker', 'Marker'],
      ]) {
        const opt = el('option', '', label);
        opt.value = id;
        kind.appendChild(opt);
      }
      kind.value = isMarker ? 'marker' : 'dash';
      kind.addEventListener('change', () => {
        const next = units.map((unit) => [...unit]);
        next[i][0] = kind.value === 'marker' ? { Marker: 'circle' } : { Dash: 4 };
        commitUnits(next);
      });
      row.appendChild(kind);

      if (isMarker) {
        // A registry shape name or a single glyph — the datalist offers
        // the names without closing the field off to glyphs.
        const name = el('input');
        name.type = 'text';
        name.setAttribute('list', 'tpick-marker-names');
        name.value = draw.Marker;
        name.title = 'A shape name, or any single character';
        name.addEventListener('change', () => {
          const trimmed = name.value.trim();
          if (trimmed === '') return;
          const next = units.map((unit) => [...unit]);
          next[i][0] = { Marker: trimmed };
          commitUnits(next);
        });
        row.appendChild(name);
      } else {
        const length = el('input');
        length.type = 'number';
        length.min = '0';
        length.step = '0.5';
        length.title = 'Dash length, in line widths';
        length.value = String(draw.Dash ?? 0);
        length.addEventListener('change', () => {
          const n = Number(length.value);
          if (!Number.isFinite(n) || n < 0) return;
          const next = units.map((unit) => [...unit]);
          next[i][0] = { Dash: n };
          commitUnits(next);
        });
        row.appendChild(length);
      }

      const gapInput = el('input');
      gapInput.type = 'number';
      gapInput.min = '0';
      gapInput.step = '0.5';
      gapInput.title = 'Gap after it, in line widths';
      gapInput.value = String(gap.Gap ?? 0);
      gapInput.addEventListener('change', () => {
        const n = Number(gapInput.value);
        if (!Number.isFinite(n) || n < 0) return;
        const next = units.map((unit) => [...unit]);
        next[i][1] = { Gap: n };
        commitUnits(next);
      });
      row.appendChild(gapInput);

      const remove = el('button', 'tpick-close', '×');
      remove.type = 'button';
      remove.title = 'Remove this unit';
      remove.addEventListener('click', () =>
        commitUnits(units.filter((_, j) => j !== i)),
      );
      row.appendChild(remove);
      box.appendChild(row);
    });

    const actions = el('div', 'tpick-actions');
    const addDash = el('button', '', 'Add dash');
    addDash.type = 'button';
    addDash.title = 'Extend the pattern with a dash and a gap';
    addDash.addEventListener('click', () => commitUnits([...units, [{ Dash: 4 }, { Gap: 2 }]]));
    const addMarker = el('button', '', 'Add marker');
    addMarker.type = 'button';
    addMarker.title = 'Extend the pattern with a marker and a gap';
    addMarker.addEventListener('click', () =>
      commitUnits([...units, [{ Marker: 'circle' }, { Gap: 2 }]]),
    );
    actions.appendChild(addDash);
    actions.appendChild(addMarker);
    box.appendChild(actions);
  }

  /** A drill-in row for a nested color: swatch, summary, chevron. */
  pickerChipRow(label, inner, lens, palette) {
    const row = el('button', 'tpick-chip');
    row.type = 'button';
    row.appendChild(el('label', '', label));
    row.appendChild(swatchEl(inner, palette));
    row.appendChild(el('span', 'color-sum', summarize(inner)));
    row.appendChild(el('span', 'tpick-chevron', '›'));
    row.addEventListener('click', () => this.pickerDrill(label, lens));
    return row;
  }

  /**
   * A full-width slider row with a readout, committing on release. While
   * dragging, the readout and the picker's head swatch preview live; the
   * commit (and its re-render) waits for the gesture to end.
   */
  pickerSliderRow(label, initial, commit) {
    const row = el('div', 'tpick-row tpick-slider');
    row.appendChild(el('label', '', label));
    const slider = el('input');
    slider.type = 'range';
    slider.min = '0';
    slider.max = '1';
    slider.step = '0.01';
    slider.value = String(initial);
    const readout = el('span', 'tpick-value', String(round(initial)));
    slider.addEventListener('input', () => {
      readout.textContent = String(round(Number(slider.value)));
    });
    slider.addEventListener('change', () => commit(Number(slider.value)));
    row.appendChild(slider);
    row.appendChild(readout);
    return row;
  }

  /**
   * A length field's whole inline presence: a chip showing the summary
   * ("11 pt", "0.5× text.size"), opening the same popover the color and
   * linetype chips use. The Anchored form carries an anchor alongside the
   * number, which is what pushed editing off the cramped inline row.
   */
  lengthEditor(value, commit, opts = {}) {
    const chip = el('button', 'color-chip len-chip');
    chip.type = 'button';
    chip._ctl = { kind: 'length', value, commit, nullable: false, label: opts.label ?? 'Length' };
    if (opts.key) chip.dataset.colorKey = opts.key;
    chip.appendChild(el('span', 'color-sum', summarize(value)));
    chip.addEventListener('click', () => {
      if (this.picker?.key === opts.key) this.closePicker();
      else this.openPicker(chip);
    });
    return chip;
  }

  /**
   * A geom default's pt number: a chip summarizing the value ("5 pt"),
   * opening the popover's slider-plus-number frame — the plain-number
   * counterpart to the length chip.
   */
  ptEditor(value, commit, range, opts = {}) {
    const chip = el('button', 'color-chip len-chip');
    chip.type = 'button';
    chip._ctl = { kind: 'pt', value, commit, nullable: false, label: opts.label ?? 'Size', range };
    if (opts.key) chip.dataset.colorKey = opts.key;
    chip.appendChild(el('span', 'color-sum', `${summarize(value ?? 0)} pt`));
    chip.addEventListener('click', () => {
      if (this.picker?.key === opts.key) this.closePicker();
      else this.openPicker(chip);
    });
    return chip;
  }

  /** The pt frame: a slider over the field's range beside a number input. */
  ptPickerBody(box, value, range) {
    const [min = 0, max = 36, step = 0.1] = range ?? [];
    const current = typeof value === 'number' ? value : 0;

    const row = el('div', 'tpick-row');
    row.appendChild(el('label', '', 'Value'));
    const number = el('input');
    number.type = 'number';
    number.step = String(step);
    number.value = String(round(current));
    number.addEventListener('change', () => {
      const v = Number(number.value);
      if (!Number.isFinite(v)) return;
      this.pickerCommit(v);
    });
    row.appendChild(number);
    box.appendChild(row);

    box.appendChild(
      this.pickerSliderRow(
        '',
        Math.min(Math.max((current - min) / (max - min), 0), 1),
        (t) => this.pickerCommit(round(min + t * (max - min))),
      ),
    );
    // The slider row's readout shows the fraction; point it at pt instead.
    const sliderRow = box.lastElementChild;
    const slider = sliderRow.querySelector('input');
    const readout = sliderRow.querySelector('.tpick-value');
    const units = el('span', 'tpick-note', 'pt');
    sliderRow.appendChild(units);
    const showPt = () => {
      readout.textContent = String(round(min + Number(slider.value) * (max - min)));
    };
    slider.addEventListener('input', showPt);
    showPt();
  }

  /** Four-sided spacing; each side is a length chip keyed off the margin's own key. */
  marginEditor(value, commit, opts = {}) {
    const wrap = el('div');
    wrap.style.display = 'grid';
    wrap.style.gap = '4px';
    for (const side of ['top', 'right', 'bottom', 'left']) {
      const row = el('div', 'field');
      row.style.gridTemplateColumns = '52px 1fr';
      row.appendChild(el('label', '', side));
      row.appendChild(
        this.lengthEditor(value?.[side], (next) => commit({ ...value, [side]: next }), {
          key: opts.key ? `${opts.key}:${side}` : undefined,
          label: `${opts.label ?? 'Margin'} ${side}`,
        }),
      );
      wrap.appendChild(row);
    }
    return wrap;
  }

  /**
   * The length picker: the unit as tabs (absolute pt, × the parent, × a
   * root element) — switching carries the number across — then the number,
   * and for an anchored length the root element it reads.
   */
  lengthPickerBody(box, value) {
    const current = value != null && typeof value === 'object' ? value : { Abs: 0 };
    const kind = 'Anchored' in current ? 'Anchored' : 'Rel' in current ? 'Rel' : 'Abs';
    const factor = kind === 'Anchored' ? current.Anchored[1] : current[kind];
    const anchor = kind === 'Anchored' ? current.Anchored[0] : 'TextSize';

    const tabs = el('div', 'tpick-tabs');
    for (const [id, label] of [
      ['Abs', 'pt'],
      ['Rel', '× parent'],
      ['Anchored', '× root'],
    ]) {
      const tab = el('button', '', label);
      tab.type = 'button';
      tab.setAttribute('aria-selected', String(kind === id));
      tab.addEventListener('click', () => {
        if (id === kind) return;
        this.pickerCommit(id === 'Anchored' ? { Anchored: [anchor, factor] } : { [id]: factor });
      });
      tabs.appendChild(tab);
    }
    box.appendChild(tabs);

    const row = el('div', 'tpick-row');
    row.appendChild(el('label', '', kind === 'Abs' ? 'Size' : 'Factor'));
    const number = el('input');
    number.type = 'number';
    number.step = '0.1';
    number.value = String(factor);
    number.addEventListener('change', () => {
      const v = Number(number.value);
      if (!Number.isFinite(v)) return;
      this.pickerCommit(kind === 'Anchored' ? { Anchored: [anchor, v] } : { [kind]: v });
    });
    row.appendChild(number);
    box.appendChild(row);

    if (kind !== 'Anchored') return;
    const anchorRow = el('div', 'tpick-row');
    anchorRow.appendChild(el('label', '', 'Root'));
    const select = el('select');
    for (const [name, label] of LENGTH_ANCHORS) {
      const opt = el('option', '', label);
      opt.value = name;
      select.appendChild(opt);
    }
    select.value = anchor;
    select.addEventListener('change', () =>
      this.pickerCommit({ Anchored: [select.value, factor] }),
    );
    anchorRow.appendChild(select);
    box.appendChild(anchorRow);
    box.appendChild(
      el('p', 'tpick-note', 'Resolves against the root element, wherever this length sits.'),
    );
  }

  /**
   * The OpenType feature list's chip: the enabled tags as a summary,
   * opening the picker. `_ctl.element` carries the element body so the
   * picker can list the features the family's own tables declare.
   */
  featuresEditor(value, commit, opts = {}) {
    const chip = el('button', 'color-chip len-chip');
    chip.type = 'button';
    chip._ctl = {
      kind: 'features',
      value,
      commit,
      nullable: false,
      label: opts.label ?? 'Features',
      element: opts.element,
    };
    if (opts.key) chip.dataset.colorKey = opts.key;
    const text = tagListSummary(value ?? []);
    chip.appendChild(el('span', text ? 'color-sum' : 'color-sum empty', text || '—'));
    chip.addEventListener('click', () => {
      if (this.picker?.key === opts.key) this.closePicker();
      else this.openPicker(chip);
    });
    return chip;
  }

  /** The variations chip, like the features chip but for fvar axes. */
  variationsEditor(value, commit, opts = {}) {
    const chip = el('button', 'color-chip len-chip');
    chip.type = 'button';
    chip._ctl = {
      kind: 'variations',
      value,
      commit,
      nullable: false,
      label: opts.label ?? 'Variations',
      element: opts.element,
    };
    if (opts.key) chip.dataset.colorKey = opts.key;
    const text = tagListSummary(value ?? []);
    chip.appendChild(el('span', text ? 'color-sum' : 'color-sum empty', text || '—'));
    chip.addEventListener('click', () => {
      if (this.picker?.key === opts.key) this.closePicker();
      else this.openPicker(chip);
    });
    return chip;
  }

  /**
   * A filter field's chip: the effect's kind as the summary ("blur 2 pt",
   * "glow"), opening the filter frame. The same editor serves theme
   * elements and rich-text selectors.
   */
  filterEditor(value, commit, opts = {}) {
    const chip = el('button', 'color-chip len-chip');
    chip.type = 'button';
    chip._ctl = { kind: 'filter', value, commit, nullable: false, label: opts.label ?? 'Filter' };
    if (opts.key) chip.dataset.colorKey = opts.key;
    chip.appendChild(el('span', 'color-sum', summarize(value)));
    chip.addEventListener('click', () => {
      if (this.picker?.key === opts.key) this.closePicker();
      else this.openPicker(chip);
    });
    return chip;
  }

  /**
   * The per-side borders chip: which sides override anything ("Top, Bottom"
   * or an em dash), opening the sides frame.
   */
  sidesEditor(value, commit, opts = {}) {
    const chip = el('button', 'color-chip len-chip');
    chip.type = 'button';
    // The picker always works on a 4-slot array — a body with no side
    // overrides is [null × 4], so trailSet never walks a null root.
    chip._ctl = {
      kind: 'sides',
      value: Array.isArray(value) ? value : [null, null, null, null],
      commit: (next) => commit(next.every((side) => side == null) ? null : next),
      nullable: false,
      label: opts.label ?? 'Sides',
    };
    if (opts.key) chip.dataset.colorKey = opts.key;
    const text = sidesSummary(value);
    chip.appendChild(el('span', text ? 'color-sum' : 'color-sum empty', text || '—'));
    chip.addEventListener('click', () => {
      if (this.picker?.key === opts.key) this.closePicker();
      else this.openPicker(chip);
    });
    return chip;
  }

  /**
   * The sides frame: one drill row per side, into a frame of four rows —
   * width, color, dash, style — each either set or falling back to the
   * scalar border fields. The drilled value is a single side object; null
   * reads as the fallback and is shown with a set-it chip.
   */
  sidesPickerBody(box, value) {
    const sides = Array.isArray(value) ? value : [null, null, null, null];
    SIDE_NAMES.forEach((name, i) => {
      const row = el('button', 'tpick-chip');
      row.type = 'button';
      row.appendChild(el('label', '', name));
      const text = sideSummary(sides[i]);
      row.appendChild(el('span', text ? 'color-sum' : 'color-sum empty', text || 'inherit'));
      row.appendChild(el('span', 'tpick-chevron', '›'));
      row.addEventListener('click', () => this.pickerDrill(name, [i], 'side'));
      box.appendChild(row);
    });
  }

  /** One side's frame: width, color, dash and style rows, each drilling
   *  into its own editor; a set property also offers a
   *  clear-back-to-inherit. */
  sidePickerBody(box, side) {
    const drillRow = (label, prop, editor, preview, options) => {
      const row = el('button', 'tpick-chip');
      row.type = 'button';
      row.appendChild(el('label', '', label));
      if (preview) row.appendChild(preview);
      const text = side?.[prop] != null ? summarize(side[prop]) : '';
      row.appendChild(el('span', text ? 'color-sum' : 'color-sum empty', text || 'inherit'));
      row.appendChild(el('span', 'tpick-chevron', '›'));
      row.addEventListener('click', () => {
        // Drilling into an unset property seeds it — the drilled editors
        // edit concrete values, so an inherit row would have nothing to
        // show them.
        if (side?.[prop] == null) {
          const seed =
            prop === 'width'
              ? { Abs: 1 }
              : prop === 'color'
                ? 'Ink'
                : prop === 'style'
                  ? 'Single'
                  : [];
          const chip = this.pickerChip();
          if (!chip) return;
          const trail = [...this.picker.trail];
          trail[trail.length - 1] = { ...trail[trail.length - 1] };
          chip._ctl.commit(
            trailSet(chip._ctl.value, trail, { ...(side ?? {}), [prop]: seed }),
          );
        }
        this.pickerDrill(label, [prop], editor, undefined, options);
      });
      box.appendChild(row);
    };
    drillRow('Width', 'width', 'length');
    drillRow(
      'Color',
      'color',
      'color',
      side?.color != null ? swatchEl(side.color, this.palette()) : null,
    );
    drillRow(
      'Dash',
      'linetype',
      'linetype',
      side?.linetype != null ? dashPreviewEl(side.linetype) : null,
    );
    drillRow('Style', 'style', 'enum', null, ['Single', 'Double']);
    if (side != null && sideSummary(side) !== '') {
      const clear = el('div', 'tpick-actions');
      const button = el('button', '', 'Clear side');
      button.type = 'button';
      button.title = 'Back to the border fields, on every property';
      button.addEventListener('click', () => this.pickerCommit(null));
      clear.appendChild(button);
      box.appendChild(clear);
    }
  }

  /** A drilled enum frame: one row per option, committing on click. */
  enumPickerBody(box, value, options) {
    for (const option of options) {
      const row = el('button', 'tpick-chip');
      row.type = 'button';
      row.appendChild(el('label', '', option));
      if (option === value) row.classList.add('chosen');
      row.addEventListener('click', () => this.pickerCommit(option));
      box.appendChild(row);
    }
  }

  /**
   * The filter frame: the effect kind as tabs — switching carries over the
   * fields the kinds share — then a drill row per parameter: lengths into
   * the length frame, the color into the color frames. `innerGlowNote`
   * marks the contexts (rich-text spans and blocks) where an inner glow
   * has no silhouette to compose from and degrades to unfiltered.
   */
  filterPickerBody(box, value, { innerGlowNote = false } = {}) {
    if (value != null && typeof value === 'object' && 'Graph' in value) {
      box.appendChild(
        el(
          'p',
          'tpick-note',
          'A filter graph is beyond the picker — and beyond every current renderer.',
        ),
      );
      return;
    }
    const primitive =
      value != null && typeof value === 'object' && 'Single' in value ? value.Single : null;
    const kind =
      primitive != null && typeof primitive === 'object'
        ? (FILTER_KINDS.find(([id]) => id in primitive)?.[0] ?? 'GaussianBlur')
        : 'GaussianBlur';
    const body = { ...FILTER_KIND_DEFAULTS[kind], ...primitive?.[kind] };
    const commit = (next) => this.pickerCommit({ Single: next });

    const tabs = el('div', 'tpick-tabs');
    for (const [id, label] of FILTER_KINDS) {
      const tab = el('button', '', label);
      tab.type = 'button';
      tab.setAttribute('aria-selected', String(kind === id));
      tab.addEventListener('click', () => {
        if (id === kind) return;
        const carried = {};
        for (const [key, seed] of Object.entries(FILTER_KIND_DEFAULTS[id])) {
          carried[key] = body[key] ?? seed;
        }
        commit({ [id]: carried });
      });
      tabs.appendChild(tab);
    }
    box.appendChild(tabs);

    // Each parameter row drills in: lengths into the length frame, the
    // color into the color frames.
    const drillRow = (label, fieldKey, preview, editor) => {
      const row = el('button', 'tpick-chip');
      row.type = 'button';
      row.appendChild(el('label', '', label));
      if (preview) row.appendChild(preview);
      row.appendChild(el('span', 'color-sum', summarize(body[fieldKey])));
      row.appendChild(el('span', 'tpick-chevron', '›'));
      row.addEventListener('click', () =>
        this.pickerDrill(label, ['Single', kind, fieldKey], editor),
      );
      box.appendChild(row);
    };
    const lengthRow = (label, fieldKey) => drillRow(label, fieldKey, null, 'length');
    const colorRow = (label, fieldKey) =>
      drillRow(label, fieldKey, swatchEl(body[fieldKey], this.palette()), 'color');

    if (kind === 'GaussianBlur') {
      lengthRow('Radius σ', 'std_dev');
    } else if (kind === 'DropShadow' || kind === 'DropShadowOnly') {
      lengthRow('Offset x', 'dx');
      lengthRow('Offset y', 'dy');
      lengthRow('Radius σ', 'std_dev');
      colorRow('Color', 'color');
    } else {
      lengthRow('Width', 'width');
      lengthRow('Radius σ', 'std_dev');
      colorRow('Color', 'color');
      if (innerGlowNote) {
        box.appendChild(
          el(
            'p',
            'tpick-note',
            'An inner glow composes from a silhouette, which rich text has none of — a span or block filter degrades to unfiltered.',
          ),
        );
      }
    }
  }

  /** Feature tags worth offering when the family is generic or unknown. */
  static FALLBACK_FEATURES = [
    'liga',
    'clig',
    'calt',
    'kern',
    'tnum',
    'pnum',
    'lnum',
    'onum',
    'zero',
    'frac',
    'smcp',
    'c2sc',
    'case',
    'ss01',
    'ss02',
    'ss03',
  ];

  /**
   * The features picker: one checkbox row per tag — the family's declared
   * GSUB/GPOS features when they are known (fetched in the background and
   * rebuilt when they land), a common set otherwise — plus any tags already
   * set that the family does not declare. Checking writes value 1 and shows
   * the value field, since the wire value is a u32 and some tags take an
   * index rather than a plain on.
   */
  featuresPickerBody(box, value, element, { emptyClears = false } = {}) {
    const entries = Array.isArray(value) ? value : [];
    const present = new Map(entries.map((entry) => [tagString(entry.tag), entry.value]));
    const family = familyOf(element);
    if (family && fontInfoCached(family) == null) {
      fontInfoFetch(family, () => {
        if (this.picker) this.buildPicker();
      });
    }
    // A rich-text delta merges tag-by-tag onto its parent, so an empty
    // list is a statement: it clears what enclosing selectors set.
    if (emptyClears && entries.length === 0) {
      box.appendChild(
        el(
          'p',
          'tpick-note',
          'An empty list explicitly clears the features enclosing selectors set.',
        ),
      );
    }
    const known = fontInfoCached(family)?.features?.length
      ? fontInfoCached(family).features
      : this.constructor.FALLBACK_FEATURES;
    const tags = [...new Set([...known, ...present.keys()])].sort((a, b) =>
      (featureName(a) ?? a).localeCompare(featureName(b) ?? b),
    );
    const setFeature = (tag, val) => {
      const next = entries.filter((entry) => tagString(entry.tag) !== tag);
      if (val != null) next.push({ tag: tagBytes(tag), value: val });
      this.pickerCommit(next);
    };
    if (!family) {
      box.appendChild(
        el(
          'p',
          'tpick-note',
          'A named family would list the features its own tables declare; a generic chain shows the common set.',
        ),
      );
    }
    for (const tag of tags) {
      const row = el('div', 'tpick-row tpick-feature');
      const check = el('input');
      check.type = 'checkbox';
      const val = present.get(tag);
      // The checkbox is presence, not truth: checked means this entry
      // exists here, and its value — shown beside it — is 1 for a plain
      // on, 0 for an explicit off (which overrides a default-on), or an
      // index where the tag takes a parameter. Absent means inherit the
      // shaper's default, a different thing from 0.
      check.checked = present.has(tag);
      check.addEventListener('change', () => setFeature(tag, check.checked ? (val ?? 1) : null));
      row.appendChild(check);
      row.appendChild(el('span', 'tpick-tag', tag));
      const name = featureName(tag);
      if (name) row.appendChild(el('span', 'tpick-feature-name', name));
      if (check.checked) {
        const num = el('input');
        num.type = 'number';
        num.min = '0';
        num.max = '99';
        num.title = 'Feature value — 1 is on for binary features';
        num.value = String(val ?? 1);
        num.addEventListener('change', () => {
          const v = Math.round(Number(num.value));
          if (Number.isFinite(v)) setFeature(tag, v);
        });
        row.appendChild(num);
      }
      box.appendChild(row);
    }
  }

  /**
   * The axes picker: one row per axis the family declares — a checkbox for
   * whether the axis is set here, a slider and number over its registered
   * range — plus rows for axes already set that the family does not
   * declare. Sliders commit on release, since a commit rebuilds the tree.
   */
  variationsPickerBody(box, value, element) {
    const entries = Array.isArray(value) ? value : [];
    const present = new Map(entries.map((entry) => [tagString(entry.tag), entry.value]));
    const family = familyOf(element);
    if (family && fontInfoCached(family) == null) {
      fontInfoFetch(family, () => {
        if (this.picker) this.buildPicker();
      });
    }
    const axes = fontInfoCached(family)?.axes ?? [];
    const setAxis = (tag, val) => {
      const next = entries.filter((entry) => tagString(entry.tag) !== tag);
      if (val != null) next.push({ tag: tagBytes(tag), value: val });
      this.pickerCommit(next);
    };
    if (!axes.length) {
      box.appendChild(
        el(
          'p',
          'tpick-note',
          family
            ? `${family} declares no variable axes.`
            : 'A named family would list its variable axes here.',
        ),
      );
    }
    for (const axis of axes) {
      const row = el('div', 'tpick-row tpick-axis');
      const check = el('input');
      check.type = 'checkbox';
      const isSet = present.has(axis.tag);
      check.checked = isSet;
      check.title = isSet ? 'Clear this axis' : 'Set this axis';
      row.appendChild(check);
      const name = el('span', 'tpick-axis-name', axis.name);
      name.title = axis.tag;
      row.appendChild(name);
      const val = isSet ? present.get(axis.tag) : axis.default;
      const slider = el('input');
      slider.type = 'range';
      slider.min = String(axis.min);
      slider.max = String(axis.max);
      slider.step = String((axis.max - axis.min) / 200) || 'any';
      slider.value = String(val);
      const num = el('input');
      num.type = 'number';
      num.step = 'any';
      num.value = String(val);
      slider.disabled = !isSet;
      num.disabled = !isSet;
      slider.addEventListener('input', () => {
        num.value = slider.value;
      });
      slider.addEventListener('change', () => setAxis(axis.tag, Number(slider.value)));
      num.addEventListener('change', () => {
        const v = Number(num.value);
        if (Number.isFinite(v)) setAxis(axis.tag, v);
      });
      check.addEventListener('change', () =>
        setAxis(axis.tag, check.checked ? (present.get(axis.tag) ?? axis.default) : null),
      );
      row.appendChild(slider);
      row.appendChild(num);
      box.appendChild(row);
    }
  }

  /** A quiet full-width action button in the picker. */
  pickerAction(label, title, onClick) {
    const actions = el('div', 'tpick-actions');
    const button = el('button', '', label);
    button.type = 'button';
    button.title = title;
    button.addEventListener('click', onClick);
    actions.appendChild(button);
    return actions;
  }

  /** A control for `field` showing `value`, calling `commit(next)`. `opts`
   *  carries a color chip's identity: `key` re-finds it across re-renders
   *  (the picker survives an edit this way) and `label` titles its picker. */
  editor(field, value, commit, opts = {}) {
    switch (field.type) {
      case 'color':
        return this.colorEditor(value, commit, field.nullable, opts);
      case 'paletteColor':
        return paletteEditor(value, commit);
      case 'length':
        return this.lengthEditor(value, commit, opts);
      case 'number':
        return numberEditor(value, commit, field.range);
      case 'bool':
        return boolEditor(value, commit);
      case 'plainbool': {
        const input = el('input');
        input.type = 'checkbox';
        input.checked = Boolean(value);
        input.addEventListener('change', () => commit(input.checked));
        return input;
      }
      case 'pt':
        return this.ptEditor(value, commit, field.range, opts);
      case 'shape':
        return shapeEditor(value, commit);
      case 'enum':
        return enumEditor(field.options, value, commit);
      case 'rotation':
        return rotationEditor(value, commit);
      case 'margin':
        return this.marginEditor(value, commit, opts);
      case 'fontfamily':
        return fontFamilyEditor(value, commit);
      case 'features':
        return this.featuresEditor(value, commit, opts);
      case 'variations':
        return this.variationsEditor(value, commit, opts);
      case 'sides':
        return this.sidesEditor(value, commit, opts);
      case 'filter':
        return this.filterEditor(value, commit, opts);
      case 'weight':
        return weightEditor(value, commit);
      case 'fontstyle':
        return fontStyleEditor(value, commit);
      case 'linetype':
        return this.linetypeEditor(value, commit, opts);
      case 'richlength':
        return richLengthEditor(value, commit);
      case 'lineheight':
        return lineHeightEditor(value, commit);
      case 'richmargin':
        return richMarginEditor(value, commit);
      case 'bullets':
        return bulletsEditor(value, commit);
      case 'text': {
        const input = el('input');
        input.type = 'text';
        input.value = value ?? '';
        input.addEventListener('change', () => commit(input.value));
        return input;
      }
      default:
        return el('span', 'inherited', summarize(value));
    }
  }

  /** Apply an edit: snapshot for undo, update the JSON, re-render, apply
   *  live. The dirty indicator is the window title's star, driven by the
   *  Rust side off the `dirty` flag `onApply` sends with the theme.
   *
   *  In patch scope the edited JSON is the patch's sparse override:
   *  `undefined` deletes the key (absent = inherit the document layer),
   *  and missing ancestors are materialized first — cloned from the
   *  document theme, since the concrete containers (palette, geom
   *  defaults, axis channels) don't deserialize with fields missing. */
  edit(loc, value) {
    this.recordEdit(loc.join('.'));
    if (value === undefined) {
      deleteAt(this.theme, loc);
    } else {
      if (this.scope !== 'document') this.materialize(loc);
      setAt(this.theme, loc, value);
    }
    this.render();
    // Editors also live in the picker (a legend variant's fields), which
    // the tree rebuild does not touch.
    this.refreshPickerAfterEdit();
    this.scheduleApply();
  }

  /** Bring a patch's ThemePart JSON into the shape the editor works in,
   *  which is the document theme's: an element part's `{ value, clears }`
   *  becomes its bare `value`. The clears, which nothing here edits, are
   *  kept aside for wireTheme to put back. */
  fromPart(part) {
    this.partClears = new Map();
    for (const target of this.byPath.values()) {
      if (!FIELDS_OF[target.kind] || !target.json) continue;
      const value = getAt(part, target.json);
      const wrapped = target.root ? value : isElementValue(value) ? value.Set : null;
      if (wrapped == null || typeof wrapped !== 'object' || !('value' in wrapped)) continue;
      if (wrapped.clears?.length) this.partClears.set(target.json.join('.'), wrapped.clears);
      setAt(part, target.json, target.root ? wrapped.value : { Set: wrapped.value });
    }
    return part;
  }

  /** The theme JSON `set_theme` takes for the current scope: the document
   *  theme as edited, or the inverse of fromPart for a patch override —
   *  element bodies wrapped as parts, and every cascade-container slot
   *  present. */
  wireTheme() {
    if (this.scope === 'document' || this.theme === null) return this.theme;
    const part = structuredClone(this.theme);
    for (const target of this.byPath.values()) {
      if (!FIELDS_OF[target.kind] || !target.json) continue;
      const parent = getAt(part, target.json.slice(0, -1));
      if (parent == null || typeof parent !== 'object') continue;
      const key = target.json[target.json.length - 1];
      const value = parent[key];
      if (value == null) {
        if (target.slot) parent[key] = 'Inherit';
        continue;
      }
      const clears = this.partClears?.get(target.json.join('.')) ?? [];
      if (target.root) parent[key] = { value, clears };
      else if (isElementValue(value) && value.Set) parent[key] = { Set: { value: value.Set, clears } };
    }
    return part;
  }

  /** Ensure every ancestor of `loc` exists in the patch override, cloning
   *  the subtree the document theme has there. Edits always write whole
   *  leaves (an Element, a scalar), so ancestors are only ever containers —
   *  and containers with concrete fields must arrive complete or the
   *  ThemePart fails to deserialize. Everything under `plot` is the
   *  exception: its part types are sparse, so containers there start as the
   *  smallest shape that deserializes (see partSkeleton) rather than pinning
   *  every sibling to the document's value. */
  materialize(loc) {
    let target = this.theme;
    for (let i = 0; i < loc.length - 1; i++) {
      const key = loc[i];
      if (target[key] == null) {
        const prefix = loc.slice(0, i + 1);
        const docValue = getAt(this.documentTheme, prefix);
        if (loc[0] === 'plot') {
          target[key] = partSkeleton(prefix, docValue);
        } else {
          target[key] =
            docValue != null && typeof docValue === 'object' ? structuredClone(docValue) : {};
        }
      }
      target = target[key];
    }
  }

  /**
   * Snapshot the document before an edit, for undo. A burst of edits to one
   * field — a dragged slider, a typed number — is one step: the snapshot
   * taken before the burst still restores the state the user last saw
   * settled, so coalescing keeps the pre-burst snapshot and only extends
   * its window.
   */
  recordEdit(key) {
    const now = Date.now();
    const last = this.undoStack[this.undoStack.length - 1];
    if (last && last.key === key && now - last.time < COALESCE_MS) {
      last.time = now;
    } else {
      this.undoStack.push({
        key,
        time: now,
        theme: structuredClone(this.theme),
        labels: structuredClone(this.labels),
      });
      if (this.undoStack.length > HISTORY_LIMIT) this.undoStack.shift();
    }
    // A new edit forks the history: what was undone no longer applies.
    this.redoStack = [];
  }

  undo() {
    if (this.theme === null) return;
    const entry = this.undoStack.pop();
    if (entry === undefined) return;
    this.redoStack.push(this.snapshot());
    this.theme = entry.theme;
    this.labels = entry.labels;
    this.applyNow();
    this.resyncSession();
  }

  redo() {
    if (this.theme === null) return;
    const entry = this.redoStack.pop();
    if (entry === undefined) return;
    this.undoStack.push({ key: '', time: 0, ...this.snapshot() });
    this.theme = entry.theme;
    this.labels = entry.labels;
    this.applyNow();
    this.resyncSession();
  }

  /** Undo/redo replaced the document's labels; an open editing session
   *  still holds its pre-undo working text, and the next keystroke would
   *  write it back. Resync the session's source from the restored label.
   *  Bypasses sessionOp: the document already holds this text, and
   *  editLabel would push a history entry that forks away the redo stack. */
  async resyncSession() {
    if (!this.session) return;
    const slot = this.session.slot;
    const value = getAt(this.labels, slot.field);
    const text = typeof value === 'string' ? value : '';
    const state = await invoke('label_edit_op', {
      op: { kind: 'set_text', text },
    }).catch(() => null);
    if (state === null) {
      // The session is gone — drop the UI too.
      this.endLabelSessionUI();
      return;
    }
    this.syncFormatBar(state);
    this.placeInput(state.cursor);
    this.refreshView();
  }

  /** Undo/redo apply without the throttle: the step should show at once. */
  applyNow() {
    this.render();
    clearTimeout(this.applyTimer);
    this.applyTimer = null;
    this.sendApply();
  }

  /** Hand the scope's state to Rust, recording it as what Rust holds.
   *  Answers the apply's promise. */
  sendApply() {
    this.lastApply = Date.now();
    this.appliedJson = this.theme === null ? null : this.stateJson();
    this.applyFlight = Promise.resolve(this.onApply?.(this.wireTheme(), this.labels));
    return this.applyFlight;
  }

  /** Drop any throttled apply and debounced YAML apply unsent. For
   *  state about to be replaced wholesale; anything that must keep its
   *  edits calls flush instead. */
  cancelPendingApplies() {
    clearTimeout(this.applyTimer);
    this.applyTimer = null;
    clearTimeout(this.yamlTimer);
    this.yamlTimer = null;
  }

  /** Land every pending edit in Rust now — the throttled apply, the
   *  debounced YAML apply, and whatever is already in flight — so a
   *  save, a scope switch or a theme swap that follows sees them.
   *  Resolves once Rust has answered all of them. */
  async flush() {
    // A YAML apply can owe another (an edit typed mid-flight), so loop
    // until nothing is pending rather than draining once.
    for (;;) {
      if (this.applyTimer) {
        clearTimeout(this.applyTimer);
        this.applyTimer = null;
        await this.sendApply();
      } else if (this.yamlTimer) {
        clearTimeout(this.yamlTimer);
        this.yamlTimer = null;
        await this.applyYaml();
      } else if (this.yamlFlight) {
        await this.yamlFlight;
      } else {
        break;
      }
    }
    await this.applyFlight;
  }

  /** The scope's state (theme and labels) as comparable JSON. */
  stateJson() {
    return stableJson(this.snapshot());
  }

  /** Apply edits as a throttle, not a debounce: the first edit of a burst
   *  repaints immediately so the canvas answers a keystroke or slider drag
   *  as it happens, further edits apply at most once per APPLY_MS while the
   *  burst continues, and a trailing apply (already scheduled, never reset)
   *  guarantees the last edit lands. A debounce would wait for the burst to
   *  end, which for typing reads as the canvas lagging a word behind. */
  scheduleApply() {
    if (this.applyTimer) return;
    const wait = APPLY_MS - (Date.now() - this.lastApply);
    if (wait <= 0) {
      this.sendApply();
      return;
    }
    this.applyTimer = setTimeout(() => {
      this.applyTimer = null;
      this.sendApply();
    }, wait);
  }

  /** Whether the document differs from what is on disk — in any scope,
   *  since a save writes all of them. */
  get isDirty() {
    if (this.theme !== null && this.stateJson() !== this.savedJson) return true;
    for (const [scope, stashed] of this.histories) {
      // The loaded scope's live fields supersede its stash.
      if (scope === this.loadedScope) continue;
      if (stashed.lastJson !== stashed.savedJson) return true;
    }
    return false;
  }

  /** A save completed: the file now holds what Rust held — for every
   *  scope, since a save replays them all. For the loaded scope that is
   *  the last state applied, not the in-memory one: an edit still in
   *  the throttle missed the save, and keeps the star on until it is
   *  saved too. Stashed scopes were flushed on the way out. */
  markSaved() {
    if (this.theme !== null) this.savedJson = this.appliedJson ?? this.stateJson();
    for (const stashed of this.histories.values()) stashed.savedJson = stashed.lastJson;
  }
}

// ─── Editor controls ──────────────────────────────────────────────────────

/** Why a link destination is refused, or null when it may be inserted.
 *  A destination naming a scheme must name one of LINK_SCHEMES; one
 *  naming none (`#anchor`, `page.html`) is relative and harmless. The
 *  check runs on the text with whitespace and control characters
 *  removed, since a browser ignores them inside a scheme (`java\tscript:`). */
function linkRefusal(dest) {
  const compact = dest.replace(/[\u0000-\u0020\u007f]/g, '');
  const scheme = /^([a-z][a-z0-9+.-]*):/i.exec(compact)?.[1]?.toLowerCase();
  if (scheme === undefined || LINK_SCHEMES.includes(scheme)) return null;
  return `Links must be http:, https: or mailto: — “${scheme}:” links are not allowed.`;
}

/** JSON with every object's keys sorted, so two states that differ only
 *  in key order — an in-memory edit's appended key against Rust's
 *  serialization of the same theme — compare equal. */
function stableJson(value) {
  return JSON.stringify(value, (_, v) =>
    v && typeof v === 'object' && !Array.isArray(v)
      ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, v[k]]))
      : v,
  );
}

function el(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

// ─── Color resolution ─────────────────────────────────────────────────────
// Chips and palette swatches show the *resolved* color, so the sidebar
// needs the same evaluation the renderer does. `palette` is the panel's
// merged view: `{ anchors: { Paper, Ink, Accent }, named: { name: color } }`
// (document ∪ override in patch scope). Resolution returns an [r,g,b,a]
// array of 0–1 floats, `{ contrast: [a, b] }` for a contrast pair — which
// candidate wins depends on what is behind it, so a split swatch shows
// both — or null when a reference cannot be resolved.

function resolveColor(value, palette, seen = new Set()) {
  if (value == null) return null;
  if (typeof value === 'string') {
    const anchor = palette.anchors[value];
    return anchor ? [...anchor.components] : null;
  }
  if ('Fixed' in value) return [...value.Fixed.components];
  // A plain Color (a palette entry's concrete spelling).
  if ('components' in value) return [...value.components];
  if ('Named' in value) {
    const name = value.Named;
    if (seen.has(name) || !(name in palette.named)) return null;
    seen.add(name);
    return resolveColor(palette.named[name], palette, seen);
  }
  if ('Alpha' in value) {
    const inner = rgbaOf(resolveColor(value.Alpha[0], palette, seen));
    if (!inner) return null;
    inner[3] *= value.Alpha[1];
    return inner;
  }
  if ('Mix' in value) {
    const [a, b, t, space] = value.Mix;
    const ca = rgbaOf(resolveColor(a, palette, new Set(seen)));
    const cb = rgbaOf(resolveColor(b, palette, new Set(seen)));
    if (!ca || !cb) return null;
    return space === 'Oklab' ? mixOklab(ca, cb, t) : mixSrgb(ca, cb, t);
  }
  if ('Contrast' in value) {
    const a = rgbaOf(resolveColor(value.Contrast[0], palette, new Set(seen)));
    const b = rgbaOf(resolveColor(value.Contrast[1], palette, new Set(seen)));
    return a && b ? { contrast: [a, b] } : null;
  }
  return null;
}

/** The RGBA array of a resolution, or null for a contrast pair or a miss. */
function rgbaOf(resolved) {
  return Array.isArray(resolved) ? resolved : null;
}

function mixSrgb(a, b, t) {
  return a.map((v, i) => v + (b[i] - v) * t);
}

function mixOklab(a, b, t) {
  const la = srgbToOklab(a);
  const lb = srgbToOklab(b);
  const mixed = la.map((v, i) => v + (lb[i] - v) * t);
  const [r, g, b_] = oklabToSrgb(mixed);
  const clamp = (v) => Math.max(0, Math.min(1, v));
  return [clamp(r), clamp(g), clamp(b_), a[3] + (b[3] - a[3]) * t];
}

function srgbToLinear(c) {
  return c <= 0.04045 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4);
}

function linearToSrgb(c) {
  return c <= 0.0031308 ? 12.92 * c : 1.055 * Math.pow(c, 1 / 2.4) - 0.055;
}

function srgbToOklab([r, g, b]) {
  r = srgbToLinear(r);
  g = srgbToLinear(g);
  b = srgbToLinear(b);
  const l = Math.cbrt(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b);
  const m = Math.cbrt(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b);
  const s = Math.cbrt(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b);
  return [
    0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s,
    1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s,
    0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s,
  ];
}

function oklabToSrgb([L, a, b]) {
  const l = (L + 0.3963377774 * a + 0.2158037573 * b) ** 3;
  const m = (L - 0.1055613458 * a - 0.0638541728 * b) ** 3;
  const s = (L - 0.0894841775 * a - 1.291485548 * b) ** 3;
  return [
    linearToSrgb(4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s),
    linearToSrgb(-1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s),
    linearToSrgb(-0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s),
  ];
}

/** A resolved [r,g,b,a] of 0–1 floats as a CSS color. */
function rgbaCss([r, g, b, a]) {
  const byte = (v) => Math.round(Math.max(0, Math.min(1, v)) * 255);
  return `rgba(${byte(r)}, ${byte(g)}, ${byte(b)}, ${round(a)})`;
}

/**
 * The little color well every color shows: a checkerboard (transparency
 * reads through it) under a fill. Null gets the "none" slash, a contrast
 * pair a diagonal split, an unresolvable reference stays bare.
 */
function swatchEl(value, palette) {
  const sw = el('span', 'color-sw');
  const fill = el('span', 'color-sw-fill');
  const resolved = value == null ? null : resolveColor(value, palette);
  if (value == null) {
    sw.classList.add('none');
  } else if (resolved && !Array.isArray(resolved)) {
    const [a, b] = resolved.contrast;
    fill.style.background = `linear-gradient(135deg, ${rgbaCss(a)} 50%, ${rgbaCss(b)} 50%)`;
  } else if (resolved) {
    fill.style.background = rgbaCss(resolved);
  } else {
    sw.classList.add('unknown');
  }
  sw.appendChild(fill);
  return sw;
}

/** `#rgb` → `#rrggbb`, for the controls that take the long form only. */
function expandHex(hex) {
  if (!/^#[0-9a-fA-F]{3}$/.test(hex)) return hex;
  const [r, g, b] = hex.slice(1);
  return `#${r}${r}${g}${g}${b}${b}`.toLowerCase();
}

/** The CSS colour keywords in swatch order: greys first (dark to
 *  light), then hues around the wheel — the order the label colour
 *  popover's grid shows. Hues come from the browser's own resolution
 *  of each keyword, so the sort matches what the swatch paints. */
const CSS_COLORS_BY_HUE = (() => {
  const probe = el('span');
  probe.style.display = 'none';
  document.body.appendChild(probe);
  const rgbOf = (name) => {
    probe.style.color = name;
    const [r, g, b] = getComputedStyle(probe)
      .color.match(/\d+/g)
      .map(Number);
    return [r / 255, g / 255, b / 255];
  };
  const keyOf = (name) => {
    const [r, g, b] = rgbOf(name);
    const max = Math.max(r, g, b);
    const min = Math.min(r, g, b);
    const lightness = (max + min) / 2;
    const chroma = max - min;
    // Greys have no hue to sort by: group them first, light to dark.
    if (chroma < 0.03) return [-1, lightness];
    let hue;
    if (max === r) hue = (((g - b) / chroma) % 6) * 60;
    else if (max === g) hue = ((b - r) / chroma + 2) * 60;
    else hue = ((r - g) / chroma + 4) * 60;
    if (hue < 0) hue += 360;
    return [hue, lightness];
  };
  const keyed = CSS_COLOR_NAMES.map((name) => [name, keyOf(name)]);
  probe.remove();
  keyed.sort((a, b) => a[1][0] - b[1][0] || a[1][1] - b[1][1]);
  return keyed.map(([name]) => name);
})();

/** The hex a `@name` palette spelling resolves to against `palette`
 *  (anchors address their dedicated slots, anything else the named
 *  map) — for the swatches and wells that can only show a concrete
 *  colour. `null` for a non-palette spelling or an unknown name. */
function paletteSpellingHex(spelling, palette) {
  if (typeof spelling !== 'string' || !spelling.startsWith('@')) return null;
  const name = spelling.slice(1);
  const anchor = { paper: 'Paper', ink: 'Ink', accent: 'Accent' }[name];
  const value = anchor ?? { Named: name };
  const resolved = rgbaOf(resolveColor(value, palette));
  return resolved ? componentsToHex(resolved) : null;
}

/** A swatch for a CSS spelling (a hex code or colour name) rather than
 *  a theme value: the browser resolves it the same way the markdown
 *  span's parser does. `null` is the "none" swatch. */
function cssSwatchEl(value) {
  const sw = el('span', 'color-sw');
  const fill = el('span', 'color-sw-fill');
  if (value == null) {
    sw.classList.add('none');
  } else {
    fill.style.background = value;
  }
  sw.appendChild(fill);
  return sw;
}

/** A marker name as a single preview symbol: a unicode approximation for
 *  the registry's named shapes, the glyph itself for glyph markers. */
function markerSymbol(name) {
  const symbol = {
    circle: '●',
    square: '■',
    diamond: '◆',
    'triangle-up': '▲',
    'triangle-down': '▼',
    star: '★',
    cross: '✕',
    plus: '+',
    asterisk: '✱',
    bowtie: '⋈',
    hline: '–',
    vline: '❘',
    'square-cross': '☒',
    'circle-plus': '⊕',
    'square-plus': '⊞',
  }[String(name).toLowerCase()];
  if (symbol) return symbol;
  return [...String(name)].length <= 2 ? String(name) : '?';
}

/** The registry's point-shape names, offered for marker steps. */
const MARKER_NAMES = [
  'circle',
  'square',
  'diamond',
  'triangle-up',
  'triangle-down',
  'star',
  'cross',
  'plus',
  'asterisk',
  'bowtie',
  'hline',
  'vline',
  'square-cross',
  'circle-plus',
  'square-plus',
];

/** A step's arc length in line widths: markers occupy one unit. */
function stepUnits(step) {
  if ('Dash' in step) return step.Dash;
  if ('Gap' in step) return step.Gap;
  return 1;
}

/**
 * A linetype's steps as a little drawn sample: dashes as segments and
 * markers as symbols, laid out along the pattern's own proportions.
 * Empty steps draw solid.
 */
function dashPreviewEl(value, width = 36) {
  const steps = Array.isArray(value) ? value : [];
  const preview = el('span', 'dash-preview');
  const total = steps.reduce((n, step) => n + Math.max(stepUnits(step), 0), 0);
  if (steps.length === 0 || total <= 0) {
    preview.innerHTML =
      `<svg viewBox="0 0 ${width} 8" width="${width}" height="8" aria-hidden="true">` +
      `<line x1="1" y1="4" x2="${width - 1}" y2="4" stroke="currentColor" stroke-width="1.5"/></svg>`;
    return preview;
  }
  const scale = (width - 2) / total;
  const esc = (s) => s.replace(/&/g, '&amp;').replace(/</g, '&lt;');
  const parts = [];
  let x = 1;
  for (const step of steps) {
    const units = stepUnits(step);
    if ('Dash' in step && units > 0) {
      parts.push(
        `<line x1="${x}" y1="4" x2="${x + units * scale}" y2="4" stroke="currentColor" stroke-width="1.5"/>`,
      );
    } else if ('Marker' in step) {
      parts.push(
        `<text x="${x + 0.5 * scale}" y="4.5" text-anchor="middle" dominant-baseline="central" ` +
          `font-size="6.5" fill="currentColor">${esc(markerSymbol(step.Marker))}</text>`,
      );
    }
    x += Math.max(units, 0) * scale;
  }
  preview.innerHTML =
    `<svg viewBox="0 0 ${width} 8" width="${width}" height="8" aria-hidden="true">${parts.join('')}</svg>`;
  return preview;
}

/** A linetype's steps as "4 2" — markers as their symbols — or "solid". */
function linetypeSummary(value) {
  const steps = Array.isArray(value) ? value : [];
  if (steps.length === 0) return 'solid';
  return steps
    .map((step) =>
      'Dash' in step ? step.Dash : 'Gap' in step ? step.Gap : markerSymbol(step.Marker),
    )
    .join(' ');
}

/** The value at the end of a picker trail (see openPicker). */
function trailGet(root, trail) {
  let value = root;
  for (const frame of trail) for (const step of frame.lens) value = value[step];
  return value;
}

/** `root` with the trail's target replaced by `next`, copied along the path. */
function trailSet(root, trail, next) {
  const steps = trail.flatMap((frame) => frame.lens);
  const recur = (node, i) => {
    if (i === steps.length) return next;
    const copy = Array.isArray(node) ? [...node] : { ...node };
    copy[steps[i]] = recur(node[steps[i]], i + 1);
    return copy;
  };
  return recur(root, 0);
}

/** A palette anchor color (plain Color, always concrete). */
function paletteEditor(value, commit) {
  const picker = el('input');
  picker.type = 'color';
  picker.value = componentsToHex(value.components);
  picker.addEventListener('input', () => commit({ components: hexToComponents(picker.value) }));
  return picker;
}

/** A number plus a unit select; `units` are [wireVariant, label] pairs. */
function unitLengthEditor(value, commit, units) {
  const wrap = el('div', 'combo');
  const number = el('input');
  number.type = 'number';
  number.step = '0.1';
  const unit = el('select', 'unit');
  for (const [name, label] of units) {
    const opt = el('option', '', label);
    opt.value = name;
    unit.appendChild(opt);
  }
  const sync = () => {
    const v = Number(number.value);
    if (!Number.isFinite(v)) return;
    commit({ [unit.value]: v });
  };
  const found = units.find(([name]) => value != null && name in value);
  unit.value = found ? found[0] : units[0][0];
  number.value = found ? value[found[0]] : 0;
  number.addEventListener('change', sync);
  unit.addEventListener('change', sync);
  wrap.appendChild(number);
  wrap.appendChild(unit);
  return wrap;
}

/**
 * The root elements a Length::Anchored can read, with the labels the YAML
 * theme format spells them with (text.size &c.) — the name a user knows
 * them by.
 */
const LENGTH_ANCHORS = [
  ['TextSize', 'text.size'],
  ['TextLineheight', 'text.lineheight'],
  ['LineWidth', 'line.width'],
];
const LENGTH_ANCHOR_LABELS = Object.fromEntries(LENGTH_ANCHORS);



/** LengthSpec: marquee's four-way length (pt / ×parent / em / rem). */
function richLengthEditor(value, commit) {
  return unitLengthEditor(value, commit, [
    ['Pt', 'pt'],
    ['Relative', '×parent'],
    ['Em', 'em'],
    ['Rem', 'rem'],
  ]);
}

/** LineHeightSpec: multiple of own size / ×parent's / absolute pt. */
function lineHeightEditor(value, commit) {
  return unitLengthEditor(value, commit, [
    ['Mult', '×size'],
    ['Relative', '×parent'],
    ['Pt', 'pt'],
  ]);
}

/**
 * A number field. With `range` ([min, max, step]) it becomes a slider +
 * number combo: the slider sweeps the useful span and commits live on
 * `input`, the number stays for exact or out-of-range values. The slider
 * only *displays* clamped — the number field never clamps.
 */
function numberEditor(value, commit, range) {
  const number = el('input');
  number.type = 'number';
  number.step = range?.[2] ?? 'any';
  number.value = value;
  let slider = null;
  number.addEventListener('change', () => {
    const v = Number(number.value);
    if (!Number.isFinite(v)) return;
    if (slider) slider.value = Math.min(Math.max(v, range[0]), range[1]);
    commit(v);
  });
  if (!range) return number;
  slider = el('input');
  slider.type = 'range';
  slider.min = range[0];
  slider.max = range[1];
  slider.step = range[2] ?? 'any';
  slider.value = Math.min(Math.max(value, range[0]), range[1]);
  slider.addEventListener('input', () => {
    number.value = slider.value;
    commit(Number(slider.value));
  });
  const wrap = el('div', 'combo');
  wrap.appendChild(slider);
  wrap.appendChild(number);
  return wrap;
}

/** A shape name field: free text — glyph shapes are allowed — with the
 *  registered vector names as suggestions. */
function shapeEditor(value, commit) {
  const input = el('input');
  input.type = 'text';
  input.value = value ?? '';
  input.title = 'A shape name, or any single character';
  input.setAttribute('list', shapeDatalist().id);
  input.addEventListener('change', () => {
    const trimmed = input.value.trim();
    if (trimmed === '') return;
    commit(trimmed);
  });
  return input;
}

/** The shared datalist of registered shape names, built on first use. */
function shapeDatalist() {
  if (!shapeList) {
    shapeList = el('datalist');
    shapeList.id = 'shape-names';
    document.body.appendChild(shapeList);
    for (const name of MARKER_NAMES) {
      const option = el('option');
      option.value = name;
      shapeList.appendChild(option);
    }
  }
  return shapeList;
}
let shapeList = null;

function boolEditor(value, commit) {
  const input = el('input');
  input.type = 'checkbox';
  input.checked = Boolean(value);
  input.addEventListener('change', () => commit(input.checked));
  return input;
}

function enumEditor(options, value, commit) {
  const select = el('select');
  for (const name of options) {
    const opt = el('option', '', name);
    opt.value = name;
    select.appendChild(opt);
  }
  select.value = value;
  select.addEventListener('change', () => commit(select.value));
  return select;
}

/**
 * A circular angle selector: drag around the ring, shift snaps to 15°.
 * 0° points east and positive angles run counterclockwise, matching the
 * rotation the theme value describes. The drag previews only — the commit
 * fires on release, since a commit's re-render would end the gesture.
 */
function angleDial(degrees, commit) {
  const NS = 'http://www.w3.org/2000/svg';
  const size = 24;
  const c = size / 2;
  const r = c - 3;
  const svg = document.createElementNS(NS, 'svg');
  svg.setAttribute('class', 'angle-dial');
  svg.setAttribute('width', String(size));
  svg.setAttribute('height', String(size));
  const ring = document.createElementNS(NS, 'circle');
  ring.setAttribute('cx', String(c));
  ring.setAttribute('cy', String(c));
  ring.setAttribute('r', String(r));
  ring.setAttribute('class', 'angle-ring');
  svg.appendChild(ring);
  const arm = document.createElementNS(NS, 'line');
  arm.setAttribute('x1', String(c));
  arm.setAttribute('y1', String(c));
  arm.setAttribute('class', 'angle-arm');
  svg.appendChild(arm);
  const handle = document.createElementNS(NS, 'circle');
  handle.setAttribute('r', '2.5');
  handle.setAttribute('class', 'angle-handle');
  svg.appendChild(handle);
  const readout = el('span', 'angle-value', `${Math.round(degrees)}°`);
  const place = (deg) => {
    const rad = (-deg * Math.PI) / 180;
    const x = c + r * Math.cos(rad);
    const y = c + r * Math.sin(rad);
    arm.setAttribute('x2', String(x));
    arm.setAttribute('y2', String(y));
    handle.setAttribute('cx', String(x));
    handle.setAttribute('cy', String(y));
    readout.textContent = `${Math.round(deg)}°`;
  };
  place(degrees);
  const angleFromEvent = (e) => {
    const rect = svg.getBoundingClientRect();
    const dx = e.clientX - (rect.left + rect.width / 2);
    const dy = e.clientY - (rect.top + rect.height / 2);
    let deg = (Math.atan2(-dy, dx) * 180) / Math.PI;
    if (deg < 0) deg += 360;
    if (e.shiftKey) deg = Math.round(deg / 15) * 15;
    return Math.round(deg) % 360;
  };
  let dragging = false;
  let pending = null;
  svg.addEventListener('pointerdown', (e) => {
    e.preventDefault();
    svg.setPointerCapture(e.pointerId);
    dragging = true;
    pending = angleFromEvent(e);
    place(pending);
  });
  svg.addEventListener('pointermove', (e) => {
    if (!dragging) return;
    pending = angleFromEvent(e);
    place(pending);
  });
  svg.addEventListener('pointerup', () => {
    if (!dragging) return;
    dragging = false;
    if (pending != null) commit(pending);
    pending = null;
  });
  // An interrupted drag (touch cancelled, capture lost) ends like a release
  // would, so the dial never stays stuck mid-gesture.
  const release = () => {
    if (!dragging) return;
    dragging = false;
    if (pending != null) commit(pending);
    pending = null;
  };
  svg.addEventListener('pointercancel', release);
  svg.addEventListener('lostpointercapture', release);
  const wrap = el('span', 'angle');
  wrap.appendChild(svg);
  wrap.appendChild(readout);
  return wrap;
}

function rotationEditor(value, commit) {
  const wrap = el('div', 'combo');
  const select = el('select', 'rot');
  for (const name of ['Degrees', 'Along', 'Across']) {
    const opt = el('option', '', name);
    opt.value = name;
    select.appendChild(opt);
  }
  const isDegrees = value && typeof value === 'object' && 'Degrees' in value;
  select.value = isDegrees ? 'Degrees' : value;
  // The dial's last angle survives a switch to Along/Across and back.
  let degrees = isDegrees ? value.Degrees : 0;
  const dial = angleDial(degrees, (next) => {
    degrees = next;
    commit({ Degrees: next });
  });
  dial.hidden = !isDegrees;
  select.addEventListener('change', () => {
    dial.hidden = select.value !== 'Degrees';
    commit(select.value === 'Degrees' ? { Degrees: degrees } : select.value);
  });
  wrap.appendChild(select);
  wrap.appendChild(dial);
  return wrap;
}

/** Four-sided spacing, each side edited by `sideEditor`. */
function trblEditor(value, commit, sideEditor) {
  const wrap = el('div');
  wrap.style.display = 'grid';
  wrap.style.gap = '4px';
  for (const side of ['top', 'right', 'bottom', 'left']) {
    const row = el('div', 'field');
    row.style.gridTemplateColumns = '52px 1fr';
    row.appendChild(el('label', '', side));
    row.appendChild(sideEditor(value?.[side], (next) => commit({ ...value, [side]: next })));
    wrap.appendChild(row);
  }
  return wrap;
}



/** RichMargin: four-sided spacing of LengthSpecs. */
function richMarginEditor(value, commit) {
  return trblEditor(value, commit, richLengthEditor);
}

// System font families, fetched once from Rust on first use.
let fontListPromise = null;
function systemFonts() {
  // Dot-prefixed families are the platform's internal faces (.AppleSystemUIFont
  // and kin), not fonts a theme can name.
  if (!fontListPromise)
    fontListPromise = invoke('list_fonts')
      .then((names) => names.filter((name) => !name.startsWith('.')))
      .catch(() => []);
  return fontListPromise;
}

// One shared datalist; every family input points at it.
let fontDatalist = null;
async function fontSuggestions(input) {
  if (!fontDatalist) {
    fontDatalist = el('datalist');
    fontDatalist.id = 'font-families';
    document.body.appendChild(fontDatalist);
    for (const name of await systemFonts()) {
      const option = el('option');
      option.value = name;
      fontDatalist.appendChild(option);
    }
  }
  input.setAttribute('list', fontDatalist.id);
}

/**
 * Generic family kinds as a user spells them in the text field and back.
 * The wire form of a family chain is a sequence of entries —
 * `[{ Named: "Helvetica" }, { Generic: "SansSerif" }]`.
 */
const GENERIC_KINDS = {
  serif: 'Serif',
  'sans-serif': 'SansSerif',
  monospace: 'Mono',
  mono: 'Mono',
  cursive: 'Cursive',
  fantasy: 'Fantasy',
  'system-ui': 'SystemUi',
};
const GENERIC_SPELLINGS = {
  Serif: 'serif',
  SansSerif: 'sans-serif',
  Mono: 'monospace',
  Cursive: 'cursive',
  Fantasy: 'fantasy',
  SystemUi: 'system-ui',
};

/** One chain entry as the user spells it: a generic keyword or a name. */
function familyEntrySpelling(entry) {
  if ('Named' in entry) return entry.Named;
  return GENERIC_SPELLINGS[entry.Generic] ?? entry.Generic;
}

/** A 4-byte OpenType tag (the wire's `[u8; 4]`) as a string, and back. */
const tagString = (bytes) => String.fromCharCode(...bytes).trim();
const tagBytes = (tag) =>
  [...tag.padEnd(4, ' ').slice(0, 4)].map((ch) => ch.charCodeAt(0));

/**
 * Feature/variation entries as "liga, ss01 2" / "wght 450": a value of 1 is
 * the unmarked on state (most binary features), 0 reads "off", anything
 * else shows its number.
 */
function tagListSummary(entries) {
  return entries
    .map((entry) => {
      const tag = tagString(entry.tag);
      if (entry.value === 0) return `${tag} off`;
      return entry.value === 1 ? tag : `${tag} ${round(entry.value)}`;
    })
    .join(', ');
}

/**
 * Registered OpenType feature tags as their human-readable names (the spec's
 * "friendly name" for each). Parametrized ranges — stylistic sets and
 * character variants — are named by featureName instead of living here.
 */
const FEATURE_NAMES = {
  aalt: 'Access All Alternates',
  abvf: 'Above-base Forms',
  abvm: 'Above-base Mark Positioning',
  abvs: 'Above-base Substitutions',
  afrc: 'Alternative Fractions',
  akhn: 'Akhands',
  blwf: 'Below-base Forms',
  blwm: 'Below-base Mark Positioning',
  blws: 'Below-base Substitutions',
  calt: 'Contextual Alternates',
  case: 'Case-Sensitive Forms',
  ccmp: 'Glyph Composition / Decomposition',
  cjct: 'Conjunct Forms',
  clig: 'Contextual Ligatures',
  cpct: 'Centered CJK Punctuation',
  cpsp: 'Capital Spacing',
  cswh: 'Contextual Swash',
  curs: 'Cursive Positioning',
  c2pc: 'Petite Capitals From Capitals',
  c2sc: 'Small Capitals From Capitals',
  dist: 'Distances',
  dlig: 'Discretionary Ligatures',
  dnom: 'Denominators',
  dtls: 'Dotless Forms',
  expt: 'Expert Forms',
  falt: 'Final Glyph on Line Alternates',
  fin2: 'Terminal Forms #2',
  fin3: 'Terminal Forms #3',
  fina: 'Terminal Forms',
  flac: 'Flattened Accent Forms',
  frac: 'Fractions',
  fwid: 'Full Widths',
  half: 'Half Forms',
  haln: 'Halant Forms',
  halt: 'Alternate Half Widths',
  hist: 'Historical Forms',
  hkna: 'Horizontal Kana Alternates',
  hlig: 'Historical Ligatures',
  hngl: 'Hangul',
  hojo: 'Hojo Kanji Forms',
  hwid: 'Half Widths',
  init: 'Initial Forms',
  isol: 'Isolated Forms',
  ital: 'Italics',
  jalt: 'Justification Alternates',
  jp78: 'JIS78 Forms',
  jp83: 'JIS83 Forms',
  jp90: 'JIS90 Forms',
  jp04: 'JIS2004 Forms',
  kern: 'Kerning',
  lfbd: 'Left Bounds',
  liga: 'Standard Ligatures',
  ljmo: 'Leading Jamo Forms',
  lnum: 'Lining Figures',
  locl: 'Localized Forms',
  ltra: 'Left-to-right Alternates',
  ltrm: 'Left-to-right Mirrored Forms',
  mark: 'Mark Positioning',
  med2: 'Medial Forms #2',
  medi: 'Medial Forms',
  mgrk: 'Mathematical Greek',
  mkmk: 'Mark to Mark Positioning',
  mset: 'Mark Positioning via Substitution',
  nalt: 'Alternate Annotation Forms',
  nlck: 'NLC Kanji Forms',
  nukt: 'Nukta Forms',
  numr: 'Numerators',
  onum: 'Oldstyle Figures',
  opbd: 'Optical Bounds',
  ordn: 'Ordinals',
  ornm: 'Ornaments',
  palt: 'Proportional Alternate Widths',
  pcap: 'Petite Capitals',
  pkna: 'Proportional Kana',
  pnum: 'Proportional Figures',
  pref: 'Pre-Base Forms',
  pres: 'Pre-base Substitutions',
  pstf: 'Post-base Forms',
  psts: 'Post-base Substitutions',
  pwid: 'Proportional Widths',
  qwid: 'Quarter Widths',
  rand: 'Randomize',
  rclt: 'Required Contextual Alternates',
  rkrf: 'Rakar Forms',
  rlig: 'Required Ligatures',
  rphf: 'Reph Forms',
  rtbd: 'Right Bounds',
  rtlm: 'Right-to-left Mirrored Forms',
  ruby: 'Ruby Notation Forms',
  rvrn: 'Required Variation Alternates',
  salt: 'Stylistic Alternates',
  sinf: 'Scientific Inferiors',
  size: 'Optical Size',
  smcp: 'Small Capitals',
  smpl: 'Simplified Forms',
  ssty: 'Math Script Style Alternates',
  stch: 'Stretching Glyph Decomposition',
  subs: 'Subscript',
  sups: 'Superscript',
  swsh: 'Swash',
  titc: 'Titling',
  tjmo: 'Trailing Jamo Forms',
  tnam: 'Traditional Name Forms',
  tnum: 'Tabular Figures',
  trad: 'Traditional Forms',
  twid: 'Third Widths',
  unic: 'Unicase',
  valt: 'Alternate Vertical Metrics',
  vatu: 'Vattu Variants',
  vert: 'Vertical Writing',
  vhal: 'Alternate Vertical Half Metrics',
  vjmo: 'Vowel Jamo Forms',
  vkna: 'Vertical Kana Alternates',
  vkrn: 'Vertical Kerning',
  vpal: 'Proportional Alternate Vertical Metrics',
  vrt2: 'Vertical Alternates and Rotation',
  vrtr: 'Vertical Alternates for Rotation',
  zero: 'Slashed Zero',
};

/** A feature tag's human-readable name: the registered name, a numbered
 *  name for the parametrized ranges, or null when nothing is known. */
function featureName(tag) {
  const set = /^ss(\d{2})$/.exec(tag);
  if (set) return `Stylistic Set ${Number(set[1])}`;
  const variant = /^cv(\d{2})$/.exec(tag);
  if (variant) return `Character Variant ${Number(variant[1])}`;
  return FEATURE_NAMES[tag] ?? null;
}

/** The first named family of an element body's font chain, if there is one. */
function familyOf(element) {
  const chain = element?.font?.family;
  return Array.isArray(chain)
    ? (chain.find((entry) => 'Named' in entry)?.Named ?? null)
    : null;
}

// Per-family axes and feature tags from Rust, fetched once per family.
const fontInfoCache = new Map();

/** The cached `font_info` answer for a family, or null while in flight. */
function fontInfoCached(family) {
  return fontInfoCache.get(family) ?? null;
}

/** Fetch `font_info` for a family once; `onReady` fires when it lands. */
function fontInfoFetch(family, onReady) {
  if (fontInfoCache.has(family)) return;
  fontInfoCache.set(family, { axes: [], features: [] });
  invoke('font_info', { family })
    .then((info) => fontInfoCache.set(family, info))
    .catch(() => {})
    .finally(onReady);
}

function fontFamilyEditor(value, commit) {
  const input = el('input');
  input.type = 'text';
  input.placeholder = 'sans-serif, or names, comma-separated';
  fontSuggestions(input);
  if (Array.isArray(value)) input.value = value.map(familyEntrySpelling).join(', ');
  input.addEventListener('change', () => {
    const text = input.value.trim();
    if (text === '') return commit(null);
    commit(
      text
        .split(',')
        .map((s) => s.trim())
        .filter(Boolean)
        .map((name) => {
          const generic = GENERIC_KINDS[name.toLowerCase()];
          return generic ? { Generic: generic } : { Named: name };
        }),
    );
  });
  return input;
}

function weightEditor(value, commit) {
  const select = el('select');
  const names = {
    100: '100 Thin',
    200: '200 Extra Light',
    300: '300 Light',
    400: '400 Regular',
    500: '500 Medium',
    600: '600 Semi Bold',
    700: '700 Bold',
    800: '800 Extra Bold',
    900: '900 Black',
  };
  for (const [weight, label] of Object.entries(names)) {
    const opt = el('option', '', label);
    opt.value = weight;
    select.appendChild(opt);
  }
  select.value = String(value ?? 400);
  select.addEventListener('change', () => commit(Number(select.value)));
  return select;
}

function fontStyleEditor(value, commit) {
  const wrap = el('span');
  wrap.style.display = 'inline-flex';
  wrap.style.gap = '4px';
  wrap.style.alignItems = 'center';
  const select = el('select');
  for (const name of ['Normal', 'Italic', 'Oblique']) {
    const opt = el('option', '', name);
    opt.value = name;
    select.appendChild(opt);
  }
  const isOblique = value && typeof value === 'object';
  select.value = isOblique ? 'Oblique' : (value ?? 'Normal');
  const slant = el('input');
  slant.type = 'number';
  slant.min = '0';
  slant.max = '45';
  slant.step = '0.5';
  slant.style.width = '4.5em';
  slant.title = 'Slant in degrees';
  slant.value = isOblique ? value.Oblique : 14;
  slant.style.display = isOblique ? '' : 'none';
  select.addEventListener('change', () => {
    slant.style.display = select.value === 'Oblique' ? '' : 'none';
    commit(select.value === 'Oblique' ? { Oblique: Number(slant.value) || 14 } : select.value);
  });
  slant.addEventListener('change', () =>
    commit({ Oblique: Number(slant.value) || 14 }),
  );
  wrap.appendChild(select);
  wrap.appendChild(slant);
  return wrap;
}

/** Dash patterns as "on off on off …" in pt; empty is solid. */


/** Per-depth bullet markers, comma-separated. Committing an empty list
 *  suppresses the bullet at every depth; a single empty entry at one depth
 *  (also a suppression) isn't expressible through this control. */
function bulletsEditor(value, commit) {
  const input = el('input');
  input.type = 'text';
  input.placeholder = '•, ◦, ▪';
  input.value = (value ?? []).join(', ');
  input.addEventListener('change', () =>
    commit(
      input.value
        .split(',')
        .map((s) => s.trim())
        .filter((s) => s.length > 0),
    ),
  );
  return input;
}

/** What a field gets when its override box is first checked. */
function defaultFor(field, inherited) {
  if (inherited != null) return structuredClone(inherited);
  // Rich-text fields carry their own seed: they have no inheritance chain
  // to draw a starting value from.
  if (field.seed !== undefined) return structuredClone(field.seed);
  switch (field.type) {
    case 'color':
      return 'Ink';
    case 'length':
      return { Abs: 0 };
    case 'bool':
      return false;
    case 'enum':
      return field.options[0];
    case 'rotation':
      return { Degrees: 0 };
    case 'margin':
      return { top: { Abs: 0 }, right: { Abs: 0 }, bottom: { Abs: 0 }, left: { Abs: 0 } };
    case 'linetype':
      return [];
    case 'fontfamily':
      return [{ Generic: 'SansSerif' }];
    case 'features':
    case 'variations':
      return [];
    case 'filter':
      return { Single: { GaussianBlur: { std_dev: { Abs: 2 } } } };
    case 'weight':
      return 400;
    case 'fontstyle':
      return 'Normal';
    default:
      return null;
  }
}
