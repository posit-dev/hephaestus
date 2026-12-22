// Headless smoke test of ../../ui/yaml-schema.js against a toy schema, run
// entirely off the vendored bundle — no node_modules needed, and a
// missing bundle export fails here rather than in the app.
//
// Run with `node tests/frontend/smoke.mjs` from the crate root.

globalThis.document = {
  documentElement: { style: {} },
  createElement: () => ({ className: '', textContent: '', style: {} }),
};

const schema = {
  type: 'object',
  additionalProperties: false,
  properties: {
    title: { $ref: '#/definitions/textElement' },
    palette: {
      type: 'object',
      properties: { paper: { type: 'string', description: 'The paper color.' } },
    },
  },
  definitions: {
    textElement: {
      description: 'A text slot.',
      anyOf: [
        {
          type: 'object',
          properties: {
            size: { type: 'number', description: 'Font size.' },
            family: { type: 'string', enum: ['serif', 'sans'] },
          },
          additionalProperties: false,
        },
        { type: 'string', enum: ['inherit', 'blank'] },
      ],
    },
  },
};

globalThis.window = {
  __TAURI__: { core: { invoke: async (cmd) => {
    if (cmd === 'theme_yaml_schema') return JSON.stringify(schema);
    throw new Error(`unexpected invoke ${cmd}`);
  } } },
};

const bundle = await import('../../ui/vendor/codemirror-yaml.js');
const { schemaExtensions } = await import(new URL('../../ui/yaml-schema.js', import.meta.url));

const captured = {};
const kit = {
  ...bundle,
  linter: (source) => {
    captured.lint = source;
    return [];
  },
  lintGutter: () => [],
  hoverTooltip: (source) => {
    captured.hover = source;
    return [];
  },
};
const exts = await schemaExtensions(kit);

const state = (doc) => bundle.EditorState.create({ doc, extensions: [bundle.yaml(), exts] });

// The completion sources only read state and pos, so a plain object
// stands in for a CompletionContext.
function completeAt(text, pos = text.length) {
  const s = state(text);
  const sources = s.languageDataAt('autocomplete', pos);
  if (sources.length === 0) throw new Error('no completion source registered');
  return sources[0]({ state: s, pos, explicit: true });
}
const labels = (result) => (result?.options ?? []).map((o) => o.label).sort();

let failed = 0;
function check(name, actual, expected) {
  const ok = JSON.stringify(actual) === JSON.stringify(expected);
  if (!ok) failed++;
  console.log(`${ok ? 'ok' : 'FAIL'}  ${name}${ok ? '' : ` — got ${JSON.stringify(actual)}, want ${JSON.stringify(expected)}`}`);
}

// Top-level keys on an empty document.
check('top-level keys', labels(completeAt('')), ['palette', 'title']);
// Keys inside `title:` — the anyOf object branch.
check('nested keys through anyOf', labels(completeAt('title:\n  ')), ['family', 'size']);
// Values of `title:` — the anyOf string branch's enum.
check('keyword values', labels(completeAt('title: ')), ['blank', 'inherit']);
// Accepting a value right after the colon inserts the space.
check(
  'value after colon is spaced',
  completeAt('title:').options.find((o) => o.label === 'blank')?.apply,
  ' blank',
);
// Values of an enum property.
check('enum values', labels(completeAt('title:\n  family: ')), ['sans', 'serif']);
// Existing siblings are not re-offered.
check('siblings filtered', labels(completeAt('title:\n  size: 1.5\n  ')), ['family']);
// Ref target descriptions ride along.
{
  const result = completeAt('');
  const title = result.options.find((o) => o.label === 'title');
  check('completion info', title.info, 'A text slot.');
}

const lintDiags = (text) => captured.lint({ state: state(text) });

// An unknown key flags the key, naming the additional property.
{
  const diags = lintDiags('titel: 1\n');
  check('unknown key count', diags.length, 1);
  check('unknown key range', [diags[0].from, diags[0].to], [0, 5]);
  check('unknown key message', /unknown key/.test(diags[0].message), true);
}
// An enum violation flags the value scalar.
{
  const diags = lintDiags('title: bogus\n');
  check('enum violation count', diags.length, 1);
  check('enum violation range', [diags[0].from, diags[0].to], [7, 12]);
}
// A syntax error surfaces from the CST parser.
check('syntax error count', lintDiags('title:\n - [unclosed\n').length, 1);
// A valid document lints clean.
check('valid doc', lintDiags('title:\n  size: 1.6\n'), []);
// Hover describes the key…
{
  const tip = captured.hover({ state: state('title: blank\n') }, 2);
  check('hover key', tip?.create({}).dom.textContent, 'A text slot.');
}
// …and the value (description inherited through anyOf).
{
  const tip = captured.hover({ state: state('title: blank\n') }, 9);
  check('hover value', tip?.create({}).dom.textContent, 'A text slot.');
}

if (failed > 0) {
  console.error(`\n${failed} smoke check(s) failed`);
  process.exit(1);
}
console.log('\nall smoke checks passed');
