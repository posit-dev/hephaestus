# Vendored frontend dependencies

`codemirror-yaml.js` is a pre-bundled, minified ES module of the packages the
sidebar's YAML editor uses — `codemirror` (basicSetup),
`@codemirror/lang-yaml`, `@codemirror/lint`, `@codemirror/theme-one-dark`,
`@codemirror/autocomplete` and `yaml` (the CST parser behind the
schema-driven linting / completion / hover in `../yaml-schema.js`) — rolled
into one file so the no-build-step frontend can `import()` it. ajv was
dropped: it compiles validators with `new Function`, which the webview's CSP
refuses, and the schema's keyword subset is small enough to interpret directly.

It exports `EditorView`, `EditorState`, `Prec`, `basicSetup`, `yaml`,
`yamlLanguage`, `linter`, `lintGutter`, `setDiagnostics`, `hoverTooltip`,
`keymap`, `oneDark`, `startCompletion`, `closeCompletion`,
`acceptCompletion`, `parseDocument`, `isMap` and `isSeq`.

## Rebuilding

The recipe lives outside `ui/` (everything in `ui/` ships in the app) in
`../../vendor-build/`: `package.json` pins the direct dependencies,
`package-lock.json` the whole tree, `entry.js` is the entry point and
`rollup.config.mjs` the config (`nodeResolve({ browser: true })`, `commonjs()`,
`terser()`, `format: 'es'`).

```sh
cd vendor-build && npm ci && npm run build    # rewrites ui/vendor/codemirror-yaml.js
```

The bundle carries no version banner. The pinned versions were recovered by
rebuilding with the then-current releases, which reproduced the committed file
byte for byte (532437 bytes) — so those are the versions it was built from.
Key ones: codemirror 6.0.2, @codemirror/lang-yaml 6.1.4, @codemirror/lint
6.9.8, @codemirror/autocomplete 6.20.4, @codemirror/view 6.44.3,
@codemirror/state 6.7.6, @codemirror/theme-one-dark 6.1.3, yaml 2.9.1;
build tools rollup 5.1.0, @rollup/plugin-node-resolve 16.1.0,
@rollup/plugin-commonjs 29.1.2, @rollup/plugin-terser 1.1.0. Upgrading is a
`package.json` bump, a rebuild, and `node tests/frontend/verify.mjs` (it checks
the export list against what the UI uses).

## Licenses

The bundle includes MIT-licensed code (CodeMirror 6 and Lezer, © Marijn
Haverbeke and others) and ISC-licensed code (`yaml`, © Eemeli Aro). The notices
and full texts are in [`LICENSES`](LICENSES), which must travel with the bundle.

## Smoke tests

`tests/frontend/smoke.mjs` (crate root) exercises `ui/yaml-schema.js` against a
toy schema, running entirely off the vendored bundle
(`node tests/frontend/smoke.mjs`) — a missing bundle export fails there.
`tests/frontend/smoke-real.mjs` prints what the wiring offers against the real
agalma schema, read from the cargo registry copy `Cargo.lock` pins.
