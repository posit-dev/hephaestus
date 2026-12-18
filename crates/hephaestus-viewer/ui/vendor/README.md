# Vendored frontend dependencies

`codemirror-yaml.js` is a pre-bundled ES module of the packages the
sidebar's YAML editor uses — `codemirror` (basicSetup),
`@codemirror/lang-yaml`, `@codemirror/lint`,
`@codemirror/theme-one-dark`, `@codemirror/autocomplete`
(`startCompletion`) and `yaml` (the CST parser behind the
schema-driven linting / completion / hover in `../yaml-schema.js`) —
rolled into one file so the no-build-step frontend can `import()` it.
It exports `EditorView`, `EditorState`, `Prec`, `basicSetup`, `yaml`,
`yamlLanguage`, `linter`, `lintGutter`, `setDiagnostics`,
`hoverTooltip`, `keymap`,
`oneDark`, `startCompletion`, `closeCompletion`, `acceptCompletion`,
`parseDocument`, `isMap` and `isSeq`. ajv was dropped: it compiles
validators with `new Function`, which the webview's CSP refuses, and
the schema's keyword subset is small enough to interpret directly.

To regenerate: install those packages plus `rollup`,
`@rollup/plugin-node-resolve`, `@rollup/plugin-commonjs` and
`@rollup/plugin-terser` in a scratch directory, re-export the
eighteen names above from an entry file, and `rollup -c` with
`nodeResolve({ browser: true })`, `commonjs()` and `terser()` to
`format: 'es'`.

`smoke.mjs` exercises `../yaml-schema.js` against a toy schema,
running entirely off the vendored bundle (`node ui/vendor/smoke.mjs`
from the crate root) — a missing bundle export fails there.
`smoke-real.mjs` prints what the wiring offers against the real agalma
schema from the sibling checkout.
