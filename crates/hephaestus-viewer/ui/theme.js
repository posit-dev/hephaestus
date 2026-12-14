// The theme editor: a collapsible sidebar showing the document's theme as a
// tree of elements, with their inheritance, a fuzzy filter, and editors that
// write back through `set_theme`.
//
// The tree is schema-driven: SCHEMA declares every editable node — its sidebar
// path, its location in the theme JSON, its kind (text / line / rect /
// scalar), and its inheritance chain. The wire format is serde's default
// representation of the theme types, so the shapes edited here are:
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
const TEXT_FIELDS = [
  { key: 'color', label: 'Color', type: 'color' },
  { key: 'size_pt', label: 'Size', type: 'length' },
  { key: 'font.family', label: 'Font', type: 'fontfamily' },
  { key: 'font.weight', label: 'Weight', type: 'weight' },
  { key: 'font.style', label: 'Style', type: 'fontstyle' },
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
  { key: 'align', label: 'Align', type: 'enum', options: ['Start', 'Center', 'End'] },
  { key: 'valign', label: 'V-align', type: 'enum', options: ['Top', 'Middle', 'Bottom'] },
  { key: 'angle', label: 'Angle', type: 'rotation' },
  { key: 'lineheight', label: 'Line height', type: 'length' },
  { key: 'tracking', label: 'Tracking', type: 'length' },
  { key: 'underline', label: 'Underline', type: 'bool' },
  { key: 'strikethrough', label: 'Strikethrough', type: 'bool' },
  { key: 'margin', label: 'Margin', type: 'margin' },
  { key: 'text_stroke', label: 'Outline', type: 'color' },
  { key: 'text_linewidth_pt', label: 'Outline width', type: 'length' },
  { key: 'markdown', label: 'Markdown', type: 'bool' },
];

const LINE_FIELDS = [
  { key: 'color', label: 'Color', type: 'color' },
  { key: 'linewidth_pt', label: 'Width', type: 'length' },
  { key: 'linetype', label: 'Dash', type: 'linetype' },
  { key: 'cap', label: 'Cap', type: 'enum', options: ['Butt', 'Round', 'Square'] },
  { key: 'join', label: 'Join', type: 'enum', options: ['Bevel', 'Round', 'Miter'] },
];

const RECT_FIELDS = [
  { key: 'fill', label: 'Fill', type: 'color' },
  { key: 'color', label: 'Border', type: 'color' },
  { key: 'linewidth_pt', label: 'Border width', type: 'length' },
  { key: 'linetype', label: 'Border dash', type: 'linetype' },
  { key: 'corner_radius', label: 'Corner radius', type: 'length' },
];

const FIELDS_OF = { text: TEXT_FIELDS, line: LINE_FIELDS, rect: RECT_FIELDS };

// ─── Rich text (markdown) stylesheet ────────────────────────────────────────
//
// The sheet is an open-ended map of selector name → StyleDelta, edited by a
// dedicated node kind: selectors are added and removed, and each field is
// simply unset (null) or set. Unlike element nodes there is no inheritance
// preview — a delta's fields compose along the markdown document structure
// at each draw site, so there is no fixed "inherited value" to point at.
// `seed` is what a field gets when its checkbox is first ticked.
//
// Two StyleDelta fields are deliberately not editable here:
//   features      OpenType settings; the wire tag is a [u8; 4] byte array,
//                 which no reasonable text control edits.
//   skip_inherit  the grandparent-inheritance bitset — an advanced escape
//                 hatch, set from markup or code.
const RICH_TEXT_FIELDS = [
  // Glyph-level.
  { key: 'family', label: 'Font family', type: 'text', seed: 'sans-serif' },
  { key: 'weight', label: 'Weight', type: 'weight', seed: 700 },
  { key: 'italic', label: 'Italic', type: 'bool', seed: true },
  { key: 'width', label: 'Width ratio', type: 'number', seed: 1, range: [0.5, 2, 0.01] },
  { key: 'size', label: 'Size', type: 'richlength', seed: { Relative: 1 } },
  { key: 'color', label: 'Color', type: 'color', seed: 'Ink' },
  { key: 'tracking', label: 'Tracking (‰ em)', type: 'number', seed: 0, range: [-100, 100, 1] },
  { key: 'underline', label: 'Underline', type: 'bool', seed: true },
  { key: 'strikethrough', label: 'Strikethrough', type: 'bool', seed: true },
  { key: 'baseline', label: 'Baseline shift', type: 'richlength', seed: { Em: 0.5 } },
  { key: 'text_stroke', label: 'Outline', type: 'color', seed: 'Ink' },
  { key: 'text_stroke_width', label: 'Outline width', type: 'richlength', seed: { Pt: 1 } },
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
];

const CAP_JOIN = [
  { key: 'cap', label: 'Cap', type: 'enum', options: ['Butt', 'Round', 'Square'] },
  { key: 'join', label: 'Join', type: 'enum', options: ['Bevel', 'Round', 'Miter'] },
];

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
    };
  }
  if (kind === 'line') {
    return { color: null, linewidth_pt: null, linetype: null, cap: null, join: null };
  }
  return { fill: null, color: null, linewidth_pt: null, linetype: null, corner_radius: null };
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
        label: `${label} · ${chName}`,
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
            label: `${label} · ${chName} ${sideName}`,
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

  /**
   * A field of PerAxis at every cascade depth: all → by_channel →
   * by_channel_side. `make` describes the node at each depth from its json
   * location and chain.
   */
  function perAxis(path, label, field, make) {
    const parent = node(make(path, label, ['plot', 'axis', 'all', field], []));
    for (const [chName, ch] of CHANNELS) {
      const chPath = `${path}.${chName}`;
      const chNode = node(
        make(chPath, `${label} · ${chName}`, ['plot', 'axis', 'by_channel', ch, field], [path]),
      );
      parent.children.push(chNode);
      for (const [sideName, side] of SIDES[chName]) {
        chNode.children.push(
          node(
            make(
              `${chPath}.${sideName}`,
              `${label} · ${chName} ${sideName}`,
              ['plot', 'axis', 'by_channel_side', ch, side, field],
              [chPath, path],
            ),
          ),
        );
      }
    }
    return parent;
  }

  /** Axis element slot (title / text / line / ticks / ticks_minor). */
  function axisElement(path, label, kind, field) {
    return perAxis(path, label, field, (p, l, json, chain) => ({
      path: p,
      label: l,
      kind,
      json,
      chain: [...chain, ROOT_OF[kind]],
    }));
  }

  /** Axis scalar slot (tick lengths, gaps, title location). */
  function axisScalar(path, label, scalar, field) {
    return perAxis(path, label, field, (p, l, json, chain) => ({
      path: p,
      label: l,
      kind: 'scalar',
      json,
      chain,
      scalar,
    }));
  }

  const sections = [];

  // ── Palette ──
  // 'flat': the three anchors render as plain rows in the section's own
  // body — one expand, no per-color folding.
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
  sections.push(palette);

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
  sections.push(roots);

  // ── Plot ──
  const plot = node({ path: 'plot', label: 'Plot', kind: 'section' });
  for (const [key, label] of [
    ['title', 'Title'],
    ['subtitle', 'Subtitle'],
    ['caption', 'Caption'],
  ]) {
    plot.children.push(
      node({ path: `plot.${key}`, label, kind: 'text', json: [key], chain: ['text'] }),
    );
  }
  plot.children.push(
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
    node({
      path: 'plot.text_align_to',
      label: 'Text aligned to',
      kind: 'scalar',
      json: ['text_align_to'],
      scalar: { type: 'enum', options: ['Panel', 'Plot'] },
    }),
  );
  sections.push(plot);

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
    }),
    node({
      // Strokes over the grid lines. Only the stroke fields apply: the
      // outline takes its corner radius from the background.
      path: 'panel.border',
      label: 'Border',
      kind: 'rect',
      json: ['plot', 'panel_border'],
      chain: ['rect'],
    }),
    elementNode('panel.grid.major', 'Major grid', 'line', ['plot', 'panel_grid_major'], ['line']),
    elementNode('panel.grid.minor', 'Minor grid', 'line', ['plot', 'panel_grid_minor'], ['line']),
  );
  sections.push(panel);

  // ── Axis ──
  const axis = node({ path: 'axis', label: 'Axis', kind: 'section' });
  for (const [field, label, kind] of [
    ['title', 'Title', 'text'],
    ['text', 'Tick labels', 'text'],
    ['line', 'Axis line', 'line'],
    ['ticks', 'Ticks', 'line'],
    ['ticks_minor', 'Minor ticks', 'line'],
  ]) {
    axis.children.push(axisElement(`axis.${field}`, label, kind, field));
  }
  for (const [field, label] of [
    ['tick_length', 'Tick length'],
    ['tick_length_minor', 'Minor tick length'],
    ['tick_gap', 'Tick gap'],
    ['title_gap', 'Title gap'],
  ]) {
    axis.children.push(axisScalar(`axis.${field}`, label, { type: 'length' }, field));
  }
  axis.children.push(
    axisScalar(
      'axis.title_location',
      'Title location',
      { type: 'enum', options: ['Outside', 'Inside'] },
      'title_location',
    ),
  );
  sections.push(axis);

  // ── Legend ──
  const legend = node({ path: 'legend', label: 'Legend', kind: 'section' });
  legend.children.push(
    node({
      path: 'legend.background',
      label: 'Background',
      kind: 'rect',
      json: ['plot', 'legend', 'background'],
      chain: ['rect'],
    }),
    node({
      path: 'legend.title',
      label: 'Title',
      kind: 'text',
      json: ['plot', 'legend', 'title'],
      chain: ['axis.title', 'text'],
    }),
    node({
      path: 'legend.margin',
      label: 'Margin',
      kind: 'scalar',
      json: ['plot', 'legend', 'margin'],
      scalar: { type: 'margin' },
    }),
    node({
      path: 'legend.padding',
      label: 'Padding',
      kind: 'scalar',
      json: ['plot', 'legend', 'padding'],
      scalar: { type: 'margin' },
    }),
    node({
      path: 'legend.direction',
      label: 'Direction',
      kind: 'scalar',
      json: ['plot', 'legend', 'direction'],
      scalar: { type: 'enum', options: ['Auto', 'Horizontal', 'Vertical'] },
    }),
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
  );
  const legendAxis = node({ path: 'legend.axis', label: 'Labels & ticks', kind: 'section' });
  for (const [field, label, kind] of [
    ['text', 'Labels', 'text'],
    ['line', 'Baseline', 'line'],
    ['ticks', 'Ticks', 'line'],
    ['ticks_minor', 'Minor ticks', 'line'],
  ]) {
    legendAxis.children.push(
      node({
        path: `legend.axis.${field}`,
        label,
        kind,
        json: ['plot', 'legend', 'axis', field],
        chain: [ROOT_OF[kind]],
      }),
    );
  }
  for (const [field, label] of [
    ['tick_length', 'Tick length'],
    ['tick_gap', 'Label gap'],
  ]) {
    legendAxis.children.push(
      node({
        path: `legend.axis.${field}`,
        label,
        kind: 'scalar',
        json: ['plot', 'legend', 'axis', field],
        scalar: { type: 'length' },
      }),
    );
  }
  legend.children.push(legendAxis);
  const key = node({ path: 'legend.key', label: 'Keys', kind: 'section' });
  key.children.push(
    node({
      path: 'legend.key.frame',
      label: 'Key frame',
      kind: 'rect',
      json: ['plot', 'legend', 'key', 'frame'],
      chain: ['rect'],
    }),
  );
  for (const [field, label] of [
    ['width', 'Key width'],
    ['height', 'Key height'],
    ['spacing', 'Key spacing'],
  ]) {
    key.children.push(
      node({
        path: `legend.key.${field}`,
        label,
        kind: 'scalar',
        json: ['plot', 'legend', 'key', field],
        scalar: { type: 'length' },
      }),
    );
  }
  legend.children.push(key);
  const bar = node({ path: 'legend.bar', label: 'Colorbar', kind: 'section' });
  bar.children.push(
    node({
      path: 'legend.bar.frame',
      label: 'Bar outline',
      kind: 'rect',
      json: ['plot', 'legend', 'bar', 'frame'],
      chain: ['rect'],
    }),
    node({
      path: 'legend.bar.length',
      label: 'Length',
      kind: 'scalar',
      json: ['plot', 'legend', 'bar', 'length'],
      scalar: { type: 'length' },
    }),
    node({
      path: 'legend.bar.width',
      label: 'Width',
      kind: 'scalar',
      json: ['plot', 'legend', 'bar', 'width'],
      scalar: { type: 'length' },
    }),
  );
  legend.children.push(bar);
  sections.push(legend);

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
  sections.push(strip);

  // ── Rich text (markdown) ──
  // Selector names live in the document, not the schema, so this node kind
  // renders its children dynamically (see fillRichText).
  sections.push(
    node({
      path: 'richtext',
      label: 'Rich text (markdown)',
      kind: 'richtext',
      json: ['rich_text'],
    }),
  );

  // ── Geom defaults ──
  const geom = node({ path: 'geom', label: 'Geom defaults', kind: 'section' });
  const strokeOnly = [
    { key: 'stroke', label: 'Stroke', type: 'color', nullable: true },
    { key: 'linewidth_pt', label: 'Width', type: 'number', range: [0, 10, 0.05] },
    ...CAP_JOIN,
  ];
  const fillStroke = [
    { key: 'fill', label: 'Fill', type: 'color', nullable: true },
    { key: 'stroke', label: 'Stroke', type: 'color', nullable: true },
    { key: 'linewidth_pt', label: 'Border width', type: 'number', range: [0, 10, 0.05] },
    ...CAP_JOIN,
  ];
  // TextDefaults' background rect, tracking, decorations, glyph outline, and
  // the markdown switch.
  const textExtras = [
    { key: 'bg_fill', label: 'Background', type: 'color', nullable: true },
    { key: 'bg_stroke', label: 'Background border', type: 'color', nullable: true },
    { key: 'bg_linewidth_pt', label: 'Background border width', type: 'number', range: [0, 10, 0.05] },
    { key: 'tracking', label: 'Tracking (1/1000 em)', type: 'number', range: [-100, 100, 1] },
    { key: 'underline', label: 'Underline', type: 'plainbool' },
    { key: 'strikethrough', label: 'Strikethrough', type: 'plainbool' },
    { key: 'text_stroke', label: 'Glyph outline', type: 'color', nullable: true },
    { key: 'text_linewidth_pt', label: 'Glyph outline width', type: 'number', range: [0, 10, 0.05] },
    { key: 'markdown', label: 'Markdown', type: 'plainbool' },
  ];
  const geomGroups = [
    [
      'point',
      'Point',
      [
        { key: 'size_pt', label: 'Size', type: 'number', range: [0, 36, 0.5] },
        { key: 'shape', label: 'Shape', type: 'text' },
        { key: 'fill', label: 'Fill', type: 'color', nullable: true },
        { key: 'stroke', label: 'Stroke', type: 'color', nullable: true },
        { key: 'stroke_width_pt', label: 'Stroke width', type: 'number', range: [0, 10, 0.05] },
        { key: 'marker_outline_pt', label: 'Marker outline', type: 'number', range: [0, 10, 0.05] },
      ],
    ],
    ['line', 'Line', strokeOnly],
    ['polygon', 'Polygon', fillStroke],
    [
      'text',
      'Text',
      [
        { key: 'size_pt', label: 'Size', type: 'number', range: [0, 36, 0.5] },
        { key: 'font.weight', label: 'Weight', type: 'weight' },
        { key: 'fill', label: 'Fill', type: 'color', nullable: true },
        { key: 'anchor_x', label: 'Anchor x', type: 'number', range: [0, 1, 0.01] },
        { key: 'anchor_y', label: 'Anchor y', type: 'number', range: [0, 1, 0.01] },
        ...textExtras,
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
  sections.push(geom);

  return { sections, byPath };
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
  if (field[0] === 'legends') return 'Legend title';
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

// ─── Color conversion ─────────────────────────────────────────────────────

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
  if (Array.isArray(value)) return value.length === 0 ? 'solid' : JSON.stringify(value);
  if ('Abs' in value) return `${round(value.Abs)} pt`;
  if ('Rel' in value) return `${round(value.Rel)}×`;
  if ('Degrees' in value) return `${round(value.Degrees)}°`;
  if ('Oblique' in value) return `Oblique ${round(value.Oblique)}°`;
  if ('Fixed' in value) return componentsToHex(value.Fixed.components);
  if ('Mix' in value)
    return `${summarize(value.Mix[0])}↔${summarize(value.Mix[1])} ${round(value.Mix[2])}`;
  if ('Alpha' in value) return `${summarize(value.Alpha[0])} α${round(value.Alpha[1])}`;
  if ('components' in value) return componentsToHex(value.components);
  if ('Named' in value) return value.Named.join(', ');
  if ('top' in value) return 'margin';
  return JSON.stringify(value);
}

function round(n) {
  return Math.round(n * 1000) / 1000;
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
  constructor({ onApply, refreshView } = {}) {
    this.onApply = onApply;
    // Placeholder injection changes the layout, so entering, moving and
    // leaving label-edit mode must all redraw.
    this.refreshView = refreshView ?? (() => {});

    this.root = document.getElementById('theme-panel');
    this.filter = document.getElementById('theme-filter');
    this.tree = document.getElementById('theme-tree');

    const { sections, byPath } = buildSchema();
    this.sections = sections;
    this.byPath = byPath;

    this.theme = null;
    // The document's label text (title, axis titles, legend titles, …),
    // loaded alongside the theme and covered by the same undo history.
    this.labels = null;
    this.applyTimer = null;
    this.lastApply = 0;
    // Expanded paths survive re-renders (filtering, an edit) so the tree
    // doesn't collapse under the user's cursor.
    this.open = new Set();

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
    // Text colour: a toggle button turns the colour on/off (applying
    // the swatch's value; a caret or selection already wearing that
    // colour loses it), the swatch beside it picks the value and
    // recolours live while colour is active. The swatch must take
    // focus, so the label input's blur guard exempts the format bar;
    // focus returns to the session after each pick.
    this.colorToggle = this.formatBar.querySelector('#color-toggle');
    this.colorSwatch = this.formatBar.querySelector('#color-swatch');
    this.colorHex = this.formatBar.querySelector('#color-hex');
    this.colorToggle.addEventListener('mousedown', (event) => event.preventDefault());
    this.colorToggle.addEventListener('click', () => {
      this.sessionOp({ kind: 'format', format: { color: this.colorSwatch.value } });
    });
    this.colorSwatch.addEventListener('input', () => {
      this.colorHex.textContent = this.colorSwatch.value;
      if (this.lastLabelState?.style.color) {
        this.sessionOp({ kind: 'format', format: { color: this.colorSwatch.value } });
      }
    });
    this.colorSwatch.addEventListener('change', () => this.labelInput.focus());
    const sizePicker = this.formatBar.querySelector('input[data-style="size"]');
    sizePicker.addEventListener('change', () => {
      const size = parseFloat(sizePicker.value);
      if (Number.isFinite(size) && size > 0) {
        this.sessionOp({ kind: 'format', format: { size } });
      }
      sizePicker.value = '';
      this.labelInput.focus();
    });
    document.addEventListener('keydown', (event) => {
      if (!this.labelEdit || event.key !== 'Escape') return;
      // An open session stops propagation on Escape (it commits instead),
      // so reaching here means no session is open: leave label-edit mode.
      this.setMode('theme');
      event.stopPropagation();
    });

    this.filter.addEventListener('input', () => this.render());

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
   *  entirely: scope and every stashed history belong to the old one. */
  async load({ fresh = false } = {}) {
    if (fresh) {
      this.scope = 'document';
      this.histories.clear();
    }
    const scope = this.scopeParam();
    try {
      const [scopes, themePayload, labels] = await Promise.all([
        invoke('list_scopes'),
        invoke('get_theme', { scope }),
        invoke('get_labels', { scope }),
      ]);
      this.scopes = scopes;
      this.documentTheme = themePayload.document;
      // Patch scope edits the override layer; an absent override is an
      // empty (sparse) object, materialized per edit.
      this.theme =
        this.scope === 'document'
          ? themePayload.document
          : this.fromPart(themePayload.override ?? {});
      this.labels = labels;
    } catch {
      // No document — the panel stays empty.
      this.theme = null;
      this.documentTheme = null;
      this.labels = null;
    }
    // A fresh load is a fresh history: nothing here can be undone, and the
    // dirty star compares against this state.
    this.undoStack = [];
    this.redoStack = [];
    this.savedJson = this.theme === null ? null : JSON.stringify(this.snapshot());
    this.renderScopeSwitcher();
    this.render();
    this.updateHighlight();
  }

  clear() {
    this.theme = null;
    this.documentTheme = null;
    this.labels = null;
    this.scopes = [];
    this.scope = 'document';
    this.histories.clear();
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

  /** Switch which layer the tree edits, preserving each scope's undo
   *  history across the switch. */
  async setScope(scope) {
    if (scope === this.scope || this.theme === null) return;
    this.histories.set(this.scope, {
      undo: this.undoStack,
      redo: this.redoStack,
      savedJson: this.savedJson,
      lastJson: JSON.stringify(this.snapshot()),
    });
    this.scope = scope;
    await this.load();
    const stashed = this.histories.get(scope);
    if (stashed) {
      this.undoStack = stashed.undo;
      this.redoStack = stashed.redo;
      this.savedJson = stashed.savedJson;
    }
    this.render();
    // The new scope's empty slots become the placeholders.
    if (this.labelEdit) await this.syncPlaceholders();
  }

  /** Rebuild the scope switcher's options from the loaded scope tree.
   *  Hidden when the document is a single flat patch — then the document
   *  scope is the only meaningful one. */
  renderScopeSwitcher() {
    const sel = this.scopeSelect;
    sel.textContent = '';
    const patches = this.scopes.filter((entry) => entry.kind === 'Patch');
    // One patch and no nesting: the switcher would offer a choice between
    // two names for the same thing.
    sel.hidden = this.scopes.length <= 1;
    const doc = el('option', '', 'Document');
    doc.value = 'document';
    sel.appendChild(doc);
    for (const entry of this.scopes) {
      const indent = '  '.repeat(entry.depth);
      const label =
        entry.kind === 'Patch'
          ? `${indent}${entry.label}${entry.label === entry.id ? '' : ` (${entry.id})`}`
          : `${indent}▸ ${entry.label}`;
      const opt = el('option', '', label);
      opt.value = entry.id;
      // Nested compositions own chrome but no theme — grouping rows only.
      opt.disabled = entry.kind !== 'Patch';
      sel.appendChild(opt);
    }
    sel.value = patches.some((entry) => entry.id === this.scope) ? this.scope : 'document';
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
    if (!rect) {
      this.highlight.hidden = true;
      return;
    }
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
  // not a panel: every existing label gets a clickable outline, every
  // empty slot of the *active* scope a placeholder, and the format bar
  // shows above the plot. Scope follows the click — clicking another
  // patch's label (or bare panel, via app.js's canvas click) activates
  // that scope first, so overlapping composition- and patch-level slots
  // never compete on screen.

  /** Enter or leave label-edit mode. Entering renders the active scope's
   *  unset slots with placeholder text, laid out and styled like the real
   *  thing — the overlay only marks them. Leaving commits any open
   *  editing session. */
  /** Switch which editor the sidebar shows. Entering the Labels tab turns
   *  label-edit mode on: the active scope's unset slots render with
   *  placeholder text, laid out and styled like the real thing — the
   *  overlay marks them. Leaving the tab commits any open session. */
  async setMode(mode) {
    if (mode === this.mode) return;
    if (mode === 'labels' && this.theme === null) {
      // The sidebar may never have been opened; label editing needs the
      // same theme and labels model its edits write through.
      await this.load();
      if (this.theme === null) return;
    }
    if (mode === 'theme' && this.session) await this.endLabelSession(true);
    this.mode = mode;
    const labels = mode === 'labels';
    this.tabTheme.setAttribute('aria-selected', String(!labels));
    this.tabLabels.setAttribute('aria-selected', String(labels));
    this.filter.hidden = labels;
    this.tree.hidden = labels;
    this.labelsView.hidden = !labels;
    this.editingSlot = null;
    this.labelLayer.textContent = '';
    this.labelLayer.hidden = !labels;
    await this.syncPlaceholders();
  }

  /** Tell Rust which scope's empty slots render as placeholders and
   *  redraw. The new frame's onFrame refreshes the overlay. */
  async syncPlaceholders() {
    try {
      await invoke('set_label_placeholders', {
        on: this.labelEdit,
        scope: this.scopeParam(),
      });
    } catch {
      // No document — nothing to mark up.
      return;
    }
    this.refreshView();
  }

  /** Re-fetch slot geometry against the frame on screen and redraw the
   *  overlay. Called on every frame (app.js's onFrame) — geometry moves
   *  when the layout does. No-op outside label-edit mode. */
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
      slots = await invoke('label_slots');
    } catch {
      // No document — the layer simply stays empty.
    }
    // A stale answer (mode left while the query was in flight) is dropped.
    if (!this.labelEdit) return;
    this.renderLabelSlots(slots ?? { labels: [] });
  }

  /** Draw the overlay boxes: click targets over every label, including
   *  the active scope's placeholders (which hephaestus itself renders).
   *  The slot a session is open on wears the bare `editing` look — no
   *  veil, no border — so only Rust's painted caret and selection mark
   *  it. */
  renderLabelSlots(slots) {
    this.labelLayer.textContent = '';
    const canvas = document.getElementById('plot');
    const ox = canvas.offsetLeft;
    const oy = canvas.offsetTop;
    const place = (box, rect) => {
      box.style.left = `${ox + rect[0]}px`;
      box.style.top = `${oy + rect[1]}px`;
      box.style.width = `${Math.max(rect[2], 14)}px`;
      box.style.height = `${Math.max(rect[3], 14)}px`;
    };
    for (const slot of slots.labels) {
      // Placeholders need no overlay presentation: hephaestus draws the
      // stand-in itself, greyed, italic and underlined. The box is just
      // the click target.
      const editing = this.session && sameField(this.session.slot, slot);
      const box = el(
        'div',
        `label-slot${slot.placeholder ? ' placeholder' : ''}${editing ? ' editing' : ''}`,
      );
      place(box, slot.rect);
      box.title = slot.placeholder ? `Add ${slotLabel(slot.field).toLowerCase()}` : (slot.text ?? '');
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
        return ['title'];
      case 'subtitle':
        return ['subtitle'];
      case 'caption':
        return ['caption'];
      case 'axis': {
        const side = { bottom: [0, 0], top: [0, 1], left: [1, 0], right: [1, 1] }[rest];
        return side ? ['plot', 'axis', 'by_channel_side', side[0], side[1], 'title'] : null;
      }
      case 'legends':
        return ['plot', 'legend', 'title'];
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
    const next =
      current && typeof current === 'object' && 'Set' in current
        ? { Set: { ...current.Set, markdown: true } }
        : { Set: { markdown: true } };
    this.edit(loc, next);
    this.applyNow();
    await this.nextFrame();
  }

  /** Open a session on a slot. The first begin can fail when the slot
   *  still draws as plain text — no retained rich layout to bind to —
   *  in which case we flip its element's markdown flag and retry
   *  against the next frame. */
  async openLabelSession(slot) {
    if (this.session) await this.endLabelSession(true);
    this.editingSlot = slot;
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
    const scope = slot.scope ?? 'document';
    if (scope !== this.scope) await this.setScope(scope);
    this.session = { slot };
    // Rebuild the overlay once so the editing slot takes the bare
    // `editing` look; frame refreshes skip the rebuild while the session
    // is open (see refreshLabelSlots).
    const slots = await invoke('label_slots').catch(() => null);
    if (this.session && slots) this.renderLabelSlots(slots);
    // The caret blink lives on the frames: Rust reports the visible
    // phase per frame, so a steady refresh makes it pulse.
    this.blinkTimer = setInterval(() => this.refreshView(), 560);
    this.labelInput.value = '';
    this.labelInput.focus();
    // A no-op preedit answers the initial state: the caret rect the
    // input should sit at and the style the bar should show.
    await this.sessionOp({ kind: 'preedit', text: '' });
  }

  /** Send one op to the session and reflect the answer: sidebar model,
   *  undo history, format-bar toggles, input placement, and a repaint
   *  (the frame is the editor's rendering). */
  async sessionOp(op) {
    if (!this.session) return null;
    let state;
    try {
      state = await invoke('label_edit_op', { op });
    } catch {
      state = null;
    }
    if (state === null) {
      // The session is gone (reload, failed write) — drop the UI too.
      this.endLabelSessionUI();
      return null;
    }
    const slot = this.session.slot;
    this.editLabel(slot.field, state.text === '' ? null : state.text);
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

  /** The DOM half of closing a session. The format bar stays as it is: it
   *  belongs to the Labels tab, not the session. */
  endLabelSessionUI() {
    this.session = null;
    this.editingSlot = null;
    clearInterval(this.blinkTimer);
    this.blinkTimer = null;
    this.labelInput.blur();
    // Restore the full overlay (the editing slot regains its outline) on
    // the next frame.
    if (this.labelEdit) this.refreshLabelSlots();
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

  /** Reflect the caret's style in the bar's toggles. */
  syncFormatBar(state) {
    this.lastLabelState = state;
    for (const button of this.formatBar.querySelectorAll('button[data-format]')) {
      button.setAttribute('aria-pressed', String(Boolean(state.style[button.dataset.format])));
    }
    this.colorToggle.setAttribute('aria-pressed', String(Boolean(state.style.color)));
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
    // Focus landing inside the format bar (the colour/size pickers)
    // is not clicking away, so the session survives it.
    input.addEventListener('blur', () => {
      setTimeout(() => {
        if (this.session && !this.formatBar.contains(document.activeElement)) {
          this.endLabelSession(true);
        }
      });
    });
  }

  /** A bare-canvas click in label-edit mode (app.js routes it here):
   *  activate the scope under the cursor so its placeholders show. */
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
    this.filter.value = path;
    // Expand the node's ancestors so the filtered render shows it.
    let node = this.byPath.get(path);
    while (node) {
      this.open.add(node.path);
      node = this.parentOf(node.path);
    }
    this.render();
    const el = this.tree.querySelector(`[data-path="${CSS.escape(path)}"]`);
    if (el) {
      el.scrollIntoView({ block: 'center' });
      el.classList.add('lit');
      setTimeout(() => el.classList.remove('lit'), 1600);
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
    // popup closes, so the gesture is over and the rebuild is safe — and
    // kind selectors (a color's Ink/Mix/… choice) *need* it, since the
    // rebuild is what swaps the editor view. Checkboxes are out too: their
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
    // A 'flat' group renders its scalar children as rows in its own body;
    // every other node recurses.
    const flat = node.kind === 'flat';
    const flatRows = flat
      ? node.children.filter(
          (child) => !query || matched || fuzzyMatch(`${child.label} ${child.path}`, query),
        )
      : [];
    const kids = flat
      ? []
      : node.children.map((child) => this.renderNode(child, query, depth + 1)).filter(Boolean);
    const visible = flat ? flatRows.length : kids.length;
    if (query && !matched && visible === 0) return null;

    const box = el('div', 'tnode');
    box.dataset.path = node.path;
    box.style.setProperty('--depth', depth);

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
      if (!node.root) {
        const badge = el('span', 'tnode-badge', elementState(getAt(this.theme, node.json)));
        badge.classList.add(elementState(getAt(this.theme, node.json)).toLowerCase());
        head.appendChild(badge);
      }
    }

    box.appendChild(head);

    const isOpen = this.open.has(node.path) || (query && (matched || visible > 0));
    if (!isOpen) box.setAttribute('closed', '');
    const toggle = () => {
      if (this.open.has(node.path)) this.open.delete(node.path);
      else this.open.add(node.path);
      this.render();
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

  /** The editor area of one node: tri-state, fields, inheritance line. */
  fillBody(body, node) {
    if (node.kind === 'scalar') {
      this.fillScalar(body, node);
      return;
    }
    if (node.kind === 'richtext') {
      this.fillRichText(body, node);
      return;
    }

    const value = getAt(this.theme, node.json);

    // Inherit / Blank / Set — absent for root elements, which are always
    // concrete.
    if (!node.root) {
      const state = elementState(value);
      const row = el('div', 'field');
      row.appendChild(el('label', '', 'Element'));
      const select = el('select');
      for (const option of ['Inherit', 'Blank', 'Set']) {
        const opt = el('option', '', option);
        opt.value = option;
        opt.selected = option === state;
        select.appendChild(opt);
      }
      select.addEventListener('change', () => {
        // Patch scope: "Inherit" removes the key from the override —
        // absent is what inherits the document layer there. (Writing the
        // "Inherit" marker would skip the document's own element and
        // cascade straight to the roots.) "Set" seeds from the document's
        // body, since the override replaces the element wholesale.
        const next =
          select.value === 'Set'
            ? { Set: this.bodySeed(node) }
            : this.scope !== 'document' && select.value === 'Inherit'
              ? undefined
              : select.value;
        this.edit(node.json, next);
      });
      row.appendChild(select);
      body.appendChild(row);

      if (state === 'Blank') {
        body.appendChild(el('p', 'tnode-inherits', 'Hidden — nothing is drawn for this slot.'));
        return;
      }
      if (state === 'Inherit') {
        body.appendChild(el('p', 'tnode-inherits', this.inheritanceNote(node)));
        // Fields show what inheritance produces; checking a field's override
        // box flips the element to Set with just that field overridden.
        for (const field of FIELDS_OF[node.kind]) {
          body.appendChild(this.fieldRow(node, field, null));
        }
        return;
      }
    }

    for (const field of FIELDS_OF[node.kind]) {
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
    const current = bodyValue == null ? null : fieldGet(bodyValue, field.key);
    const effective =
      current != null
        ? { value: current, source: null }
        : this.resolveField(node, field.key);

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
      fieldSet(body, field.key, toggle.checked ? defaultFor(field, effective.value) : null);
      this.edit(node.json, node.root ? body : { Set: body });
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
      row.appendChild(this.editor(field, current, (next) => {
        const body = structuredClone(elementBody(getAt(this.theme, node.json)));
        fieldSet(body, field.key, next);
        this.edit(node.json, node.root ? body : { Set: body });
      }));
    }

    row.appendChild(toggle);
    return row;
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
  resolveField(node, fieldKey) {
    for (const layer of this.layers()) {
      for (const ancestor of node.chain) {
        const target = this.byPath.get(ancestor);
        if (!target) continue;
        const value = getAt(layer, target.json);
        if (elementState(value) !== 'Set') continue;
        const field = fieldGet(elementBody(value), fieldKey);
        if (field != null) return { value: field, source: ancestor };
      }
    }
    const fallback = fieldGet(CONCRETE[node.kind], fieldKey);
    return { value: fallback, source: 'built-in defaults' };
  }

  /** Scalar nodes (lengths, margins, enums, palette colors, geom values). */
  fillScalar(body, node) {
    const value = getAt(this.theme, node.json);
    const scalar = node.scalar;

    // AxisTheme fields are Option<> with a cascade; every other scalar here
    // is concrete — including geom colors, whose null means "none", not
    // "inherit". In patch scope an absent key (undefined) also means
    // "inherit — from the document layer", and gets the same treatment.
    const optional =
      node.path.startsWith('axis.') || (this.scope !== 'document' && value === undefined);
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
        row.appendChild(this.editor(scalar, value, (next) => this.edit(node.json, next)));
      }
      const toggle = el('input', 'override');
      toggle.type = 'checkbox';
      toggle.checked = value != null;
      toggle.title = toggle.checked ? 'Clear (inherit)' : 'Override';
      toggle.addEventListener('change', () =>
        this.edit(
          node.json,
          toggle.checked
            ? (this.resolveScalar(node).value ?? scalar.options?.[0] ?? { Abs: 0 })
            : null,
        ),
      );
      row.appendChild(toggle);
      body.appendChild(row);
      return;
    }

    body.appendChild(this.editor(scalar, value, (next) => this.edit(node.json, next)));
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
      this.editor(node.scalar, value, (next) => this.edit(node.json, next)),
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
   * The markdown stylesheet: one collapsible box per selector, plus an add
   * row. Selectors live in the document rather than the schema, so the boxes
   * are rendered here directly — they reuse the tnode styling with their
   * open state tracked under synthetic `richtext.<name>` paths.
   */
  fillRichText(body, node) {
    const entries = getAt(this.theme, node.json)?.entries ?? {};
    const query = this.filter.value.trim();
    const names = Object.keys(entries)
      .sort((a, b) => a.localeCompare(b))
      .filter((name) => !query || fuzzyMatch(name, query));

    for (const name of names) {
      const delta = entries[name] ?? {};
      const selPath = `richtext.${name}`;
      const setCount = Object.keys(delta).filter(
        (key) => key !== 'skip_inherit' && delta[key] != null,
      ).length;

      const box = el('div', 'tnode tsel');
      // Re-root the depth: selector boxes nest inside the section's body.
      box.style.setProperty('--depth', 0);
      const head = el('div', 'tnode-head');
      const twist = el('button', 'tnode-twist expandable');
      twist.type = 'button';
      twist.tabIndex = -1;
      head.appendChild(twist);
      head.appendChild(el('span', 'tnode-label', name));
      head.appendChild(el('span', 'tnode-badge', setCount === 0 ? 'empty' : `${setCount} set`));
      const remove = el('button', 'tsel-remove', 'Remove');
      remove.type = 'button';
      remove.title = `Remove the “${name}” selector`;
      remove.addEventListener('click', (event) => {
        event.stopPropagation();
        const next = { ...(getAt(this.theme, node.json)?.entries ?? {}) };
        delete next[name];
        this.open.delete(selPath);
        this.edit([...node.json, 'entries'], next);
      });
      head.appendChild(remove);
      box.appendChild(head);

      const isOpen = this.open.has(selPath) || (query && fuzzyMatch(name, query));
      if (!isOpen) box.setAttribute('closed', '');
      const toggle = () => {
        if (this.open.has(selPath)) this.open.delete(selPath);
        else this.open.add(selPath);
        this.render();
      };
      twist.addEventListener('click', (event) => {
        event.stopPropagation();
        toggle();
      });
      head.addEventListener('click', () => toggle());

      const fields = el('div', 'tnode-body');
      for (const field of RICH_TEXT_FIELDS) {
        fields.appendChild(this.richFieldRow(node, name, field, delta));
      }
      box.appendChild(fields);
      body.appendChild(box);
    }

    if (names.length === 0) {
      body.appendChild(
        el('p', 'tnode-inherits', query ? 'No selectors match the filter.' : 'The sheet is empty.'),
      );
    }

    // Add row: a name input plus a button. The new selector starts as an
    // empty delta — serde's `default` reads `{}` as "all fields unset".
    const addRow = el('div', 'tsel-add');
    const input = el('input');
    input.type = 'text';
    input.placeholder = 'New selector name…';
    const add = el('button', '', 'Add selector');
    add.type = 'button';
    const create = () => {
      const name = input.value.trim();
      if (name === '') return;
      const current = getAt(this.theme, node.json)?.entries ?? {};
      if (name in current) {
        // Already there: just open it.
        this.open.add(`richtext.${name}`);
        this.render();
        return;
      }
      this.open.add(`richtext.${name}`);
      this.edit([...node.json, 'entries'], { ...current, [name]: {} });
    };
    add.addEventListener('click', create);
    input.addEventListener('keydown', (event) => {
      if (event.key === 'Enter') create();
    });
    addRow.appendChild(input);
    addRow.appendChild(add);
    body.appendChild(addRow);
  }

  /**
   * One StyleDelta field row: a checkbox marking the field set, and the
   * editor when it is. No inheritance preview — unset means the field
   * simply plays no part wherever the selector applies.
   */
  richFieldRow(node, name, field, delta) {
    const current = delta[field.key];
    const commitDelta = (next) =>
      this.edit([...node.json, 'entries', name], { ...delta, [field.key]: next });

    const row = el('div', 'field');
    row.appendChild(el('label', '', field.label));

    const toggle = el('input', 'override');
    toggle.type = 'checkbox';
    toggle.checked = current != null;
    toggle.title = toggle.checked ? 'Clear this field' : 'Set this field';
    toggle.addEventListener('change', () =>
      commitDelta(toggle.checked ? defaultFor(field, null) : null),
    );

    if (current == null) {
      row.classList.add('inheriting');
      row.appendChild(el('span', 'inherited', 'unset'));
    } else {
      row.appendChild(this.editor(field, current, commitDelta));
    }
    row.appendChild(toggle);
    return row;
  }

  // ─── Editors ────────────────────────────────────────────────────────────

  /** A control for `field` showing `value`, calling `commit(next)`. */
  editor(field, value, commit) {
    switch (field.type) {
      case 'color':
        return colorEditor(value, commit, field.nullable);
      case 'paletteColor':
        return paletteEditor(value, commit);
      case 'length':
        return lengthEditor(value, commit);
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
      case 'enum':
        return enumEditor(field.options, value, commit);
      case 'rotation':
        return rotationEditor(value, commit);
      case 'margin':
        return marginEditor(value, commit);
      case 'fontfamily':
        return fontFamilyEditor(value, commit);
      case 'weight':
        return weightEditor(value, commit);
      case 'fontstyle':
        return fontStyleEditor(value, commit);
      case 'linetype':
        return linetypeEditor(value, commit);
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
    this.lastApply = Date.now();
    this.onApply?.(this.wireTheme(), this.labels);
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
      this.lastApply = Date.now();
      this.onApply?.(this.wireTheme(), this.labels);
      return;
    }
    this.applyTimer = setTimeout(() => {
      this.applyTimer = null;
      this.lastApply = Date.now();
      this.onApply?.(this.wireTheme(), this.labels);
    }, wait);
  }

  /** Whether the document differs from what was last loaded or saved — in
   *  any scope, since a save writes all of them. */
  get isDirty() {
    if (this.theme !== null && JSON.stringify(this.snapshot()) !== this.savedJson) return true;
    for (const stashed of this.histories.values()) {
      if (stashed.lastJson !== stashed.savedJson) return true;
    }
    return false;
  }

  /** The on-disk document now matches the edited one (after a save) — for
   *  every scope, since a save replays them all. */
  markSaved() {
    if (this.theme !== null) this.savedJson = JSON.stringify(this.snapshot());
    for (const stashed of this.histories.values()) stashed.savedJson = stashed.lastJson;
  }
}

// ─── Editor controls ──────────────────────────────────────────────────────

function el(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

/** ThemeColor: palette anchors plus fixed, mix, and alpha pickers. */
function colorEditor(value, commit, nullable) {
  const wrap = el('div', 'combo');
  const select = el('select');
  const isFixed = value != null && typeof value === 'object' && 'Fixed' in value;
  const isMix = value != null && typeof value === 'object' && 'Mix' in value;
  const isAlpha = value != null && typeof value === 'object' && 'Alpha' in value;
  const isCustom = value != null && typeof value === 'object' && !isFixed && !isMix && !isAlpha;
  const options = ['Paper', 'Ink', 'Accent', 'Fixed', 'Mix', 'Alpha'];
  if (nullable) options.unshift('None');
  if (isCustom) options.push('Custom');
  for (const name of options) {
    const opt = el('option', '', name);
    opt.value = name;
    select.appendChild(opt);
  }
  select.value =
    value == null && nullable
      ? 'None'
      : isFixed
        ? 'Fixed'
        : isMix
          ? 'Mix'
          : isAlpha
            ? 'Alpha'
            : isCustom
              ? 'Custom'
              : value;

  // Selecting a kind commits a default for it at once; the re-render then
  // shows that kind's controls.
  select.addEventListener('change', () => {
    if (select.value === 'None') commit(null);
    else if (select.value === 'Fixed') commit({ Fixed: { components: hexToComponents('#000000') } });
    else if (select.value === 'Mix') commit({ Mix: ['Paper', 'Ink', 0.5, 'Srgb'] });
    else if (select.value === 'Alpha') commit({ Alpha: ['Ink', 0.5] });
    else if (select.value !== 'Custom') commit(select.value);
  });
  wrap.appendChild(select);

  if (isFixed) {
    const picker = el('input');
    picker.type = 'color';
    picker.value = componentsToHex(value.Fixed.components);
    picker.addEventListener('input', () =>
      commit({ Fixed: { components: hexToComponents(picker.value) } }),
    );
    wrap.appendChild(picker);
  }
  if (isMix) wrap.appendChild(mixEditor(value.Mix, commit));
  if (isAlpha) {
    const [inner, alpha] = value.Alpha;
    const box = el('div', 'mix');
    box.appendChild(
      colorEditor(inner, (next) => commit({ Alpha: [next, alpha] }), false),
    );
    const fracRow = el('div', 'mix-row');
    const slider = el('input');
    slider.type = 'range';
    slider.min = '0';
    slider.max = '1';
    slider.step = '0.01';
    slider.value = String(alpha);
    const readout = el('span', 'mix-value', String(round(alpha)));
    // Commit on release, not per tick: a commit re-renders the panel, which
    // would replace the slider mid-drag.
    slider.addEventListener('input', () => {
      readout.textContent = String(round(Number(slider.value)));
    });
    slider.addEventListener('change', () => commit({ Alpha: [inner, Number(slider.value)] }));
    fracRow.appendChild(slider);
    fracRow.appendChild(readout);
    box.appendChild(fracRow);
    wrap.appendChild(box);
  }
  return wrap;
}

/** Mix(a, b, t, space): endpoint colors, blend fraction, color space. */
function mixEditor(mix, commit) {
  const [a, b, t, space] = mix;
  const box = el('div', 'mix');

  const endpoints = el('div', 'mix-row');
  endpoints.appendChild(colorEditor(a, (next) => commit({ Mix: [next, b, t, space] }), false));
  endpoints.appendChild(el('span', 'mix-arrow', '↔'));
  endpoints.appendChild(colorEditor(b, (next) => commit({ Mix: [a, next, t, space] }), false));
  box.appendChild(endpoints);

  const fracRow = el('div', 'mix-row');
  const slider = el('input');
  slider.type = 'range';
  slider.min = '0';
  slider.max = '1';
  slider.step = '0.01';
  slider.value = String(t);
  const readout = el('span', 'mix-value', String(round(t)));
  // Commit on release, not per tick: a commit re-renders the panel, which
  // would replace the slider mid-drag.
  slider.addEventListener('input', () => {
    readout.textContent = String(round(Number(slider.value)));
  });
  slider.addEventListener('change', () => commit({ Mix: [a, b, Number(slider.value), space] }));
  fracRow.appendChild(slider);
  fracRow.appendChild(readout);
  fracRow.appendChild(
    enumEditor(['Srgb', 'Oklab'], space, (next) => commit({ Mix: [a, b, t, next] })),
  );
  box.appendChild(fracRow);
  return box;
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

function lengthEditor(value, commit) {
  return unitLengthEditor(value, commit, [
    ['Abs', 'pt'],
    ['Rel', '×'],
  ]);
}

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

function rotationEditor(value, commit) {
  const wrap = el('div', 'combo');
  const select = el('select');
  for (const name of ['Degrees', 'Along', 'Across']) {
    const opt = el('option', '', name);
    opt.value = name;
    select.appendChild(opt);
  }
  const degrees = el('input');
  degrees.type = 'number';
  degrees.step = '1';
  const isDegrees = value && typeof value === 'object' && 'Degrees' in value;
  select.value = isDegrees ? 'Degrees' : value;
  degrees.value = isDegrees ? value.Degrees : 0;
  degrees.hidden = !isDegrees;
  const sync = () => {
    degrees.hidden = select.value !== 'Degrees';
    commit(select.value === 'Degrees' ? { Degrees: Number(degrees.value) || 0 } : select.value);
  };
  select.addEventListener('change', sync);
  degrees.addEventListener('change', sync);
  wrap.appendChild(select);
  wrap.appendChild(degrees);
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

function marginEditor(value, commit) {
  return trblEditor(value, commit, lengthEditor);
}

/** RichMargin: four-sided spacing of LengthSpecs. */
function richMarginEditor(value, commit) {
  return trblEditor(value, commit, richLengthEditor);
}

// System font families, fetched once from Rust on first use.
let fontListPromise = null;
function systemFonts() {
  if (!fontListPromise) fontListPromise = invoke('list_fonts').catch(() => []);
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

function fontFamilyEditor(value, commit) {
  const input = el('input');
  input.type = 'text';
  input.placeholder = 'sans-serif, or names, comma-separated';
  fontSuggestions(input);
  // A generic is a bare string; `'Named' in value` on one would throw.
  if (typeof value === 'string') input.value = value;
  else if (value && 'Named' in value) input.value = value.Named.join(', ');
  input.addEventListener('change', () => {
    const text = input.value.trim();
    if (text === '') return commit(null);
    const generics = { serif: 'Serif', 'sans-serif': 'SansSerif', monospace: 'Monospace' };
    if (generics[text.toLowerCase()]) return commit(generics[text.toLowerCase()]);
    commit({ Named: text.split(',').map((s) => s.trim()).filter(Boolean) });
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
function linetypeEditor(value, commit) {
  const input = el('input');
  input.type = 'text';
  input.placeholder = 'solid, or e.g. 4 2';
  const steps = value ?? [];
  input.value = steps
    .map((step) => ('Dash' in step ? step.Dash : 'Gap' in step ? step.Gap : null))
    .filter((n) => n != null)
    .join(' ');
  input.addEventListener('change', () => {
    const numbers = input.value
      .trim()
      .split(/\s+/)
      .filter(Boolean)
      .map(Number);
    if (numbers.some((n) => !Number.isFinite(n) || n < 0)) return;
    const steps = numbers.map((n, i) => (i % 2 === 0 ? { Dash: n } : { Gap: n }));
    if (steps.length % 2 === 1) steps.push({ Gap: numbers[0] ?? 0 });
    commit(steps);
  });
  return input;
}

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
      return 'SansSerif';
    case 'weight':
      return 400;
    case 'fontstyle':
      return 'Normal';
    default:
      return null;
  }
}
