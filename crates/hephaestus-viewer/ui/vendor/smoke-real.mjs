// The same wiring as smoke.mjs, but against the real agalma schema
// from the sibling checkout — a quick end-to-end look at what the
// editor will offer. Prints rather than asserts.
//
// Run with `node ui/vendor/smoke-real.mjs` from the crate root.

globalThis.document = {
  documentElement: { style: {} },
  createElement: () => ({ className: '', textContent: '', style: {} }),
};
globalThis.window = {
  __TAURI__: { core: { invoke: async (cmd) => {
    if (cmd === 'theme_yaml_schema') {
      const { readFileSync } = await import('node:fs');
      return readFileSync(
        new URL('../../../../../agalma/schema/theme-yaml.schema.json', import.meta.url),
        'utf8',
      );
    }
    throw new Error(`unexpected invoke ${cmd}`);
  } } },
};

const bundle = await import('./codemirror-yaml.js');
const { schemaExtensions } = await import(new URL('../yaml-schema.js', import.meta.url));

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
function completeAt(text, pos = text.length) {
  const s = state(text);
  const sources = s.languageDataAt('autocomplete', pos);
  return sources[0]({ state: s, pos, explicit: true });
}
const labels = (r) => (r?.options ?? []).map((o) => o.label);

console.log('root keys:', labels(completeAt('')).slice(0, 12).join(', '), '…');
console.log('plot keys:', labels(completeAt('plot:\n  ')).join(', '));
console.log('axis keys:', labels(completeAt('plot:\n  axis:\n    ')).join(', '));
console.log('text_align_to values:', labels(completeAt('text_align_to: ')).join(', '));

const good = 'title: { size: 1.6 }\nplot:\n  panel:\n    background: { fill: "#f8f8f8" }\n';
console.log('valid doc diagnostics:', captured.lint({ state: state(good) }).length);
const bad = 'title: { size: huge }\nplot:\n  backgrund: red\n';
for (const d of captured.lint({ state: state(bad) })) {
  console.log(`diagnostic [${d.from}-${d.to}]: ${d.message.slice(0, 120)}`);
}
const tip = captured.hover({ state: state('title: blank\n') }, 2);
console.log('hover title:', tip?.create({}).dom.textContent);
