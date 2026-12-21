// Check the frontend, and the seam between it and Rust.
//
// Node has no DOM, so nothing here can exercise a canvas — which is exactly
// why the checks are shaped the way they are. The failures worth catching are
// the *silent* ones: a `getElementById` that returns null because an id was
// renamed in the HTML, an `invoke` naming a command that no longer exists, a
// `listen` on an event Rust never emits. None of those is a compile error on
// either side, and all three present as a window that does nothing.
//
// `crates/hephaestus-wasm/verify-dist.mjs` is the precedent, and the bargain
// is the same: a crude static check against finding out from a user.
//
// Run with `node tests/frontend/verify.mjs` from the crate root. It lives
// outside `ui/` because everything in `ui/` is embedded in the app binary.

import { execFileSync } from 'node:child_process';
import { existsSync, mkdtempSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { homedir, tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const here = fileURLToPath(new URL('.', import.meta.url));
const root = join(here, '..', '..');
const read = (path) => readFileSync(join(root, path), 'utf8');

/**
 * A file from the `agalma` crate the viewer is built against: the registry
 * copy of the version `Cargo.lock` pins, so a clean clone with a populated
 * cargo cache needs no sibling checkout. Null when no copy is available, which
 * makes the check using it a no-op rather than a false alarm.
 */
function agalmaFile(relative) {
  const lock = read('Cargo.lock').match(/name = "agalma"\nversion = "([^"]+)"/);
  if (!lock) return null;
  const cargoHome = process.env.CARGO_HOME ?? join(homedir(), '.cargo');
  const registry = join(cargoHome, 'registry', 'src');
  if (!existsSync(registry)) return null;
  for (const index of readdirSync(registry)) {
    const path = join(registry, index, `agalma-${lock[1]}`, relative);
    if (existsSync(path)) return readFileSync(path, 'utf8');
  }
  return null;
}

/** Every Rust source in the crate, so a constant cannot hide in a new file. */
function rustSources(dir = 'src') {
  const out = [];
  for (const entry of readdirSync(join(root, dir), { withFileTypes: true })) {
    const path = `${dir}/${entry.name}`;
    if (entry.isDirectory()) out.push(...rustSources(path));
    else if (entry.name.endsWith('.rs')) out.push(read(path));
  }
  return out;
}

const MODULES = ['ui/app.js', 'ui/view.js', 'ui/frame.js', 'ui/theme.js', 'ui/yaml-schema.js'];

const failures = [];
const checks = [];

function check(name, run) {
  try {
    run();
    checks.push(name);
  } catch (error) {
    failures.push(`${name}: ${error.message}`);
  }
}

function assert(condition, message) {
  if (!condition) throw new Error(message);
}

// ─── Every module parses ────────────────────────────────────────────────────

check('every module is syntactically valid ES', () => {
  const scratch = mkdtempSync(join(tmpdir(), 'hephaestus-viewer-verify-'));
  for (const module of MODULES) {
    // `--check` decides module vs script by extension, and these are `.js`
    // loaded as modules by a `type="module"` tag.
    const copy = join(scratch, module.replace('ui/', '').replace(/\.js$/, '.mjs'));
    writeFileSync(copy, read(module));
    try {
      execFileSync(process.execPath, ['--check', copy], { stdio: 'pipe' });
    } catch (error) {
      throw new Error(`${module} does not parse:\n${error.stderr?.toString() ?? error.message}`);
    }
  }
});

// ─── Imports resolve to real exports ────────────────────────────────────────

check('every import names something its module exports', () => {
  const exportsOf = new Map();
  for (const module of MODULES) {
    const names = new Set();
    const source = read(module);
    for (const match of source.matchAll(/export\s+(?:const|function|class|async function)\s+(\w+)/g)) {
      names.add(match[1]);
    }
    exportsOf.set(module.replace('ui/', './'), names);
  }

  for (const module of MODULES) {
    const source = read(module);
    for (const match of source.matchAll(/import\s*\{([^}]+)\}\s*from\s*'([^']+)'/g)) {
      const [, list, from] = match;
      if (!from.startsWith('./')) continue;
      const available = exportsOf.get(from);
      assert(available, `${module} imports from ${from}, which is not one of the modules`);
      for (const name of list.split(',').map((entry) => entry.trim()).filter(Boolean)) {
        assert(
          available.has(name),
          `${module} imports ${name} from ${from}, which does not export it`,
        );
      }
    }
  }
});

// ─── The DOM the code expects is the DOM the HTML has ───────────────────────

check('every element the code looks up exists in index.html', () => {
  const html = read('ui/index.html');
  const ids = new Set([...html.matchAll(/\sid="([^"]+)"/g)].map((match) => match[1]));

  let lookups = 0;
  for (const module of MODULES) {
    const source = read(module);
    const found = [
      ...[...source.matchAll(/getElementById\((['"`])([^'"`$]+)\1\)/g)].map((m) => m[2]),
      // Every `#id` in a selector string handed to querySelector(All), either
      // quote style — `#a > .b #c` names two.
      ...[...source.matchAll(/querySelector(?:All)?\((['"`])([^'"`]+)\1\)/g)].flatMap((m) =>
        [...m[2].matchAll(/#([A-Za-z_][\w-]*)/g)].map((id) => id[1]),
      ),
    ];
    for (const id of found) {
      lookups += 1;
      assert(ids.has(id), `${module} looks up #${id}, which index.html does not define`);
    }
  }
  assert(lookups > 0, 'no id lookups found — the check lost its anchor');
});

check('index.html loads the entry module and the stylesheet', () => {
  const html = read('ui/index.html');
  assert(html.includes('type="module" src="app.js"'), 'index.html does not load app.js as a module');
  assert(html.includes('href="style.css"'), 'index.html does not load style.css');
});

// ─── The seam with Rust ─────────────────────────────────────────────────────

check('every invoked command is registered in Rust', () => {
  const lib = read('src/lib.rs');
  const handler = lib.match(/generate_handler!\[([^\]]+)\]/);
  assert(handler, 'src/lib.rs has no generate_handler! list');
  const registered = new Set(
    handler[1]
      .split(',')
      .map((entry) => entry.trim().replace(/^commands::/, ''))
      .filter(Boolean),
  );

  const invoked = new Set();
  for (const module of MODULES) {
    for (const match of read(module).matchAll(/invoke\('([^']+)'/g)) invoked.add(match[1]);
  }

  for (const name of invoked) {
    assert(registered.has(name), `the frontend invokes ${name}, which Rust does not register`);
  }
  for (const name of registered) {
    // A command nothing calls is dead surface, and the only place that shows
    // up is here — `pub fn` in a lib target draws no dead-code warning.
    assert(invoked.has(name), `Rust registers ${name}, which the frontend never invokes`);
  }
});

/** The text between the bracket at `open` and its match, strings skipped. */
function balanced(source, open, rust = false) {
  const pairs = { '{': '}', '(': ')', '[': ']' };
  let depth = 0;
  for (let i = open; i < source.length; i += 1) {
    const ch = source[i];
    if (ch === '/' && source[i + 1] === '/') {
      while (i < source.length && source[i] !== '\n') i += 1;
    } else if (ch === '/' && source[i + 1] === '*') {
      i = source.indexOf('*/', i + 2) + 1;
    } else if (!rust && (ch === "'" || ch === '"' || ch === '`')) {
      for (i += 1; i < source.length && source[i] !== ch; i += 1) if (source[i] === '\\') i += 1;
    } else if (pairs[ch]) depth += 1;
    else if (ch === '}' || ch === ')' || ch === ']') {
      depth -= 1;
      if (depth === 0) return source.slice(open + 1, i);
    }
  }
  throw new Error(`unbalanced brackets near: ${source.slice(open, open + 60)}`);
}

/** Split on commas that sit at bracket depth zero (`<>` too when asked). */
function topLevel(text, angles = false) {
  // `angles` marks Rust, where `'_` is a lifetime rather than a string.
  const parts = [];
  let depth = 0;
  let start = 0;
  for (let i = 0; i < text.length; i += 1) {
    const ch = text[i];
    if (!angles && (ch === "'" || ch === '"' || ch === '`')) {
      for (i += 1; i < text.length && text[i] !== ch; i += 1) if (text[i] === '\\') i += 1;
    } else if ('{[('.includes(ch) || (angles && ch === '<')) depth += 1;
    else if ('}])'.includes(ch) || (angles && ch === '>' && text[i - 1] !== '-')) depth -= 1;
    else if (ch === ',' && depth === 0) {
      parts.push(text.slice(start, i));
      start = i + 1;
    }
  }
  parts.push(text.slice(start));
  return parts.map((part) => part.trim()).filter(Boolean);
}

const camel = (name) => name.replace(/_(\w)/g, (_, ch) => ch.toUpperCase());

check('the argument keys each invoke passes are the Rust parameters, camelCased', () => {
  // Tauri converts a command's snake_case parameters to camelCase on the
  // wire. A key that matches no parameter is dropped, and a required
  // parameter nobody supplies fails the call — both only at runtime.
  const INJECTED = /^(?:tauri::)?(?:AppHandle|WebviewWindow|Window|State|Webview)\b/;
  const commands = new Map();
  const rust = read('src/commands.rs');
  for (const match of rust.matchAll(/#\[tauri::command\]\s*pub async fn (\w+)\s*\(/g)) {
    const params = topLevel(balanced(rust, match.index + match[0].length - 1, true), true)
      .map((param) => {
        const colon = param.indexOf(':');
        return { name: param.slice(0, colon).trim(), type: param.slice(colon + 1).trim() };
      })
      .filter((param) => !INJECTED.test(param.type));
    commands.set(match[1], params);
  }
  assert(commands.size > 10, 'src/commands.rs yielded almost no #[tauri::command] functions');

  let calls = 0;
  for (const module of MODULES) {
    const source = read(module);
    for (const match of source.matchAll(/invoke\('(\w+)'\s*(?:,\s*)?/g)) {
      const name = match[1];
      const params = commands.get(name);
      if (!params) continue; // the registration check reports unknown names
      calls += 1;
      const after = match.index + match[0].length;
      let body = null;
      if (source[after] === '{') body = balanced(source, after);
      else if (/^[A-Za-z_]\w*\s*\)/.test(source.slice(after, after + 40))) {
        // `invoke('x', args)`: the nearest literal the variable was bound to.
        const variable = source.slice(after).match(/^(\w+)/)[1];
        const decl = [...source.slice(0, match.index).matchAll(
          new RegExp(`(?:const|let)\\s+${variable}\\s*=\\s*\\{`, 'g'),
        )].pop();
        if (decl) body = balanced(source, decl.index + decl[0].length - 1);
      }
      const entries = body === null ? [] : topLevel(body);
      const spreads = entries.some((entry) => entry.startsWith('...'));
      const keys = entries
        .filter((entry) => !entry.startsWith('...'))
        .map((entry) => entry.match(/^(?:\[[^\]]*\]|['"]?[\w$]+['"]?)/)?.[0].replace(/['"]/g, ''));
      const wanted = new Map(params.map((param) => [camel(param.name), param]));
      for (const key of keys) {
        assert(
          wanted.has(key),
          `${module}: invoke('${name}') passes "${key}", but Rust takes ${[...wanted.keys()].join(', ') || 'no arguments'}`,
        );
      }
      if (body === null && source[after] !== ')' && !spreads && params.length) {
        // an argument shape this parser cannot read — do not guess
        continue;
      }
      if (!spreads) {
        for (const [key, param] of wanted) {
          assert(
            keys.includes(key) || /^Option\s*</.test(param.type),
            `${module}: invoke('${name}') never passes required "${key}"`,
          );
        }
      }
    }
  }
  assert(calls > 10, 'found almost no invoke calls — the check lost its anchor');
});

check('every window method the frontend calls has its capability permission', () => {
  // `close` and `destroy` are outside the window plugin's default set, and a
  // denied invoke fails silently in the webview.
  const REQUIRED = {
    close: 'core:window:allow-close',
    destroy: 'core:window:allow-destroy',
    setTitle: 'core:window:allow-set-title',
    setSize: 'core:window:allow-set-size',
    setPosition: 'core:window:allow-set-position',
    minimize: 'core:window:allow-minimize',
    maximize: 'core:window:allow-maximize',
    toggleMaximize: 'core:window:allow-toggle-maximize',
    setFocus: 'core:window:allow-set-focus',
    hide: 'core:window:allow-hide',
    show: 'core:window:allow-show',
    setFullscreen: 'core:window:allow-set-fullscreen',
    startDragging: 'core:window:allow-start-dragging',
  };
  const capability = JSON.parse(read('capabilities/default.json'));
  const granted = new Set(capability.permissions);
  let used = 0;
  for (const module of MODULES) {
    const source = read(module);
    const handles = new Set(['getCurrentWindow()']);
    for (const m of source.matchAll(/(?:const|let)\s+(\w+)\s*=\s*getCurrentWindow\(\)/g)) {
      handles.add(m[1]);
    }
    for (const handle of handles) {
      const escaped = handle.replace(/[()]/g, '\\$&');
      for (const call of source.matchAll(new RegExp(`${escaped}\\s*\\.\\s*(\\w+)\\(`, 'g'))) {
        used += 1;
        const permission = REQUIRED[call[1]];
        assert(permission, `${module} calls window.${call[1]}(), which this check has no permission mapped for`);
        assert(
          granted.has(permission),
          `${module} calls window.${call[1]}(), but capabilities/default.json lacks ${permission}`,
        );
      }
    }
  }
  assert(used > 0, 'no window calls found — the check lost its anchor');
});

check('the theme picker’s built-ins are agalma’s own list', () => {
  // The picker's built-in group is hand-copied from agalma's variant
  // table — the names are what `extends` resolves, so a drift offers a
  // theme the loader would reject.
  const words = agalmaFile('src/yaml/words.rs');
  if (words === null) return;
  const agalma = [...words.matchAll(/\("(\w+)", Theme::\w+\),?/g)].map((match) => match[1]);
  const commands = read('src/commands.rs');
  const table = commands.match(/const BUILTIN_THEMES: &\[\(&str, &str\)\] = &\[([\s\S]*?)\];/);
  assert(table, 'src/commands.rs has no BUILTIN_THEMES table');
  const viewer = [...table[1].matchAll(/\("(\w+)", "\w+"\)/g)].map((match) => match[1]);
  assert(
    JSON.stringify(viewer) === JSON.stringify(agalma),
    `built-ins drifted: viewer has ${viewer}, agalma has ${agalma}`,
  );
});

check('every event listened for is one Rust emits', () => {
  const rust = rustSources().join('\n');
  const emitted = new Set(
    [...rust.matchAll(/pub const EVENT_\w+: &str = "([^"]+)"/g)].map((match) => match[1]),
  );

  const listened = new Set();
  for (const module of MODULES) {
    for (const match of read(module).matchAll(/listen\('([^']+)'/g)) listened.add(match[1]);
  }

  for (const name of listened) {
    assert(emitted.has(name), `the frontend listens for ${name}, which Rust never emits`);
  }
  for (const name of emitted) {
    assert(listened.has(name), `Rust emits ${name}, which the frontend ignores`);
  }
});

check('the export dialog offers exactly the formats Rust can write', () => {
  const html = read('ui/index.html');
  const offered = new Set(
    [...html.matchAll(/<option value="(\w+)">[^<]*(?:image|drawing|document)<\/option>/g)].map(
      (match) => match[1],
    ),
  );
  const rust = read('src/render/export.rs');
  const variants = rust.match(/pub enum ExportFormat \{([^}]+)\}/);
  assert(variants, 'src/render/export.rs has no ExportFormat enum');
  const writable = new Set(
    variants[1]
      .split(',')
      .map((entry) => entry.trim().toLowerCase())
      .filter(Boolean),
  );

  for (const name of offered) {
    assert(writable.has(name), `the dialog offers ${name}, which ExportFormat has no variant for`);
  }
  for (const name of writable) {
    assert(offered.has(name), `ExportFormat can write ${name}, which the dialog does not offer`);
  }
});

check('the pixel ceiling the dialog enforces is the crate’s own', () => {
  const app = read('ui/app.js');
  const limit = app.match(/MAX_EXPORT_PX = (\d+)/);
  assert(limit, 'ui/app.js states no export pixel ceiling');
  const backend = readFileSync(join(root, '../../src/backend/mod.rs'), 'utf8');
  const crateLimit = backend.match(/pub const MAX_TEXTURE_DIMENSION: u32 = (\d+)/);
  assert(crateLimit, 'src/backend/mod.rs states no MAX_TEXTURE_DIMENSION');
  assert(
    limit[1] === crateLimit[1],
    `the dialog clamps at ${limit[1]} px where the crate's limit is ${crateLimit[1]} px`,
  );
});

check('the open path cannot panic before the render thread exists', () => {
  // `RunEvent::Opened` fires ~9 ms *before* `setup` on a first launch by
  // double-click, so anything on that path that reaches for managed state
  // with the panicking accessor loses the document silently — a panic inside
  // a spawned task is swallowed, and the app just comes up empty.
  const lib = read('src/lib.rs');
  const deliver = lib.slice(lib.indexOf('fn deliver'), lib.indexOf('fn vacant_label'));
  assert(deliver.length > 0, 'src/lib.rs has no deliver function');
  assert(
    !/\bstate::<Render>\(\)/.test(deliver),
    'deliver() uses the panicking state::<Render>(); it must use try_state, ' +
      'because it runs before setup has managed it',
  );
  assert(
    /try_state::<Render>\(\)/.test(deliver),
    'deliver() should check for the render thread with try_state',
  );
  assert(
    /PendingOpens/.test(deliver),
    'deliver() should buffer paths that arrive before the render thread',
  );
  // …and the buffer has to be drained, or a first launch opens nothing.
  assert(
    /PendingOpens>\(\)\.drain\(\)/.test(lib),
    'nothing drains PendingOpens, so a buffered document would never open',
  );
});

// ─── The frame parser, against bytes laid out by hand ───────────────────────

await check_async('the frame parser reads a header laid out to the Rust layout', async () => {
  const frame = await import(pathToFileURL(join(root, 'ui/frame.js')).href);

  const width = 640;
  const height = 480;
  const bytes = new Uint8Array(frame.HEADER_LEN + 8);
  const view = new DataView(bytes.buffer);
  bytes.set([0x48, 0x45, 0x50, 0x46], 0); // "HEPF"
  view.setUint16(4, 1, true); // version
  view.setUint8(6, 0b11); // png + draft
  view.setUint8(7, frame.STATUS_OK);
  view.setUint32(8, width, true);
  view.setUint32(12, height, true);
  view.setUint32(16, 192_000, true); // dpi × 1000
  view.setUint32(20, 5, true); // tab
  view.setUint32(24, 77, true); // seq
  view.setUint32(28, 8, true); // payload length

  const header = frame.parseHeader(frame.asBytes(bytes));
  assert(header.status === frame.STATUS_OK, 'status');
  assert(header.png === true, 'the PNG flag was not read');
  assert(header.draft === true, 'the draft flag was not read');
  assert(header.width === width && header.height === height, 'size');
  assert(header.dpi === 192, `dpi came out ${header.dpi}`);
  assert(header.tab === 5 && header.seq === 77, 'tab or seq');
  assert(header.payloadLength === 8, 'payload length');

  // Anything that is not a frame has to be refused rather than read as pixels.
  for (const bad of [new Uint8Array(4), new Uint8Array(frame.HEADER_LEN)]) {
    let threw = false;
    try {
      frame.parseHeader(bad);
    } catch {
      threw = true;
    }
    assert(threw, 'a buffer that is not a frame was accepted');
  }
});

// ─── The window model ──────────────────────────────────────────────────────

check('no command takes a document id — the window is the document', () => {
  // One window shows one document, so Rust reads it off the window the
  // request came from. A `tab` on the wire would be a second source of truth
  // for something the window already is, and the two could disagree.
  for (const module of MODULES) {
    const source = read(module);
    for (const match of source.matchAll(/invoke\('([^']+)',\s*\{([^}]*)\}/g)) {
      const [, name, args] = match;
      assert(
        !/\btab\b\s*:/.test(args),
        `${module} passes a tab id to ${name}; the window already identifies the document`,
      );
    }
  }
});

check('every menu item reaches something that handles it', () => {
  // A menu id is a string agreed on in two files and checked by nobody: Rust
  // names it, emits it, and the frontend switches on it. A rename on either
  // side leaves a menu item that silently does nothing. The keyboard fallback
  // off macOS goes through the same `act`, so this covers it too.
  const lib = read('src/lib.rs');
  const app = read('ui/app.js');

  const ids = [...lib.matchAll(/MenuItem::with_id\(\s*app,\s*"([^"]+)"/g)].map((m) => m[1]);
  assert(ids.length > 0, 'no menu items found in src/lib.rs — has the menu moved?');

  const dispatch = lib.slice(lib.indexOf('fn dispatch_menu'));
  for (const id of ids) {
    // Anything Rust acts on itself never reaches the frontend.
    if (dispatch.includes(`id == "${id}"`)) continue;
    assert(
      app.includes(`case '${id}':`),
      `menu item "${id}" is emitted to the frontend but ui/app.js has no case for it`,
    );
  }
});

check('every frontend-handled menu item has an off-macOS keybinding', () => {
  // Menu accelerators only *fire* on macOS, where the menu is the
  // application's; elsewhere the keystroke goes to the webview, so app.js
  // binds the same keys through the same `act`. An item missing there works
  // from the menu but not from the keyboard — exactly the kind of half-done
  // wiring nothing else reports.
  const lib = read('src/lib.rs');
  const app = read('ui/app.js');

  const dispatch = lib.slice(lib.indexOf('fn dispatch_menu'));
  const ids = [...lib.matchAll(/MenuItem::with_id\(\s*app,\s*"([^"]+)"/g)]
    .map((m) => m[1])
    .filter((id) => !dispatch.includes(`id == "${id}"`));

  const fallback = app.slice(app.indexOf('if (!APPLE)'));
  assert(fallback.includes('keydown'), 'the off-macOS keybinding block is gone');
  for (const id of ids) {
    assert(
      fallback.includes(`'${id}'`),
      `menu item "${id}" has no keybinding in the off-macOS block`,
    );
  }
});

check('macOS windows are tabbed together by a shared identifier', () => {
  // The whole of the native tab bar is this: windows sharing a tabbing
  // identifier are grouped by AppKit. Lose it and every document becomes a
  // detached window with no tab bar at all.
  const windows = read('src/windows.rs');
  assert(
    /TABBING_IDENTIFIER: &str = "[^"]+"/.test(windows),
    'src/windows.rs declares no tabbing identifier',
  );
  assert(
    windows.includes('.tabbing_identifier(TABBING_IDENTIFIER)'),
    'the window builder does not apply the tabbing identifier',
  );
  // A window strip drawn in the webview would compete with the native bar.
  const html = read('ui/index.html');
  assert(
    !/id="tabs"/.test(html),
    'index.html still has a drawn tab strip, which the native tab bar replaces',
  );
});

check('the capability matches the labels windows are actually given', () => {
  // Windows are created at runtime, so their labels are generated. A
  // capability naming a label no window has means every command is denied and
  // the window silently does nothing.
  const capability = JSON.parse(read('capabilities/default.json'));
  const windows = read('src/windows.rs');
  const pattern = windows.match(/format!\("(doc-)\{\}"/);
  assert(pattern, 'src/windows.rs does not build labels with a recognizable prefix');
  const prefix = pattern[1];
  assert(
    capability.windows.some((glob) => glob === '*' || glob.startsWith(prefix)),
    `capabilities/default.json matches ${JSON.stringify(capability.windows)}, ` +
      `which does not cover labels like ${prefix}1`,
  );
});

check('appendChild is never handed a string', () => {
  // appendChild takes a Node; a string throws HierarchyRequestError in a real
  // DOM. In the theme panel that exception escaped render() before the apply
  // timer was scheduled, so every edit made with the filter active — which is
  // every edit after a pick — silently never reached Rust. Text belongs in
  // createTextNode or an element's textContent.
  for (const module of MODULES) {
    const source = read(module);
    // Match per line: a single-line call's argument is captured whole, a
    // multi-line call's first line captures empty and is always safe.
    for (const match of source.matchAll(/appendChild\((.*)/g)) {
      const argument = match[1].trim();
      assert(
        !/\.slice\(|^['"`]/.test(argument),
        `${module} passes ${argument} to appendChild, which throws on a string`,
      );
    }
  }
});

check('the override box is never hidden on an inheriting row', () => {
  // .field.inheriting hides the row's value control; an unqualified `input`
  // selector once hid the override checkbox too, and every inherited field
  // became read-only. Any rule hiding inputs there must exempt .override.
  const css = read('ui/style.css');
  for (const match of css.matchAll(/\.field\.inheriting[^{]*\{/g)) {
    const selector = match[0];
    if (!/input|select/.test(selector)) continue;
    assert(
      selector.includes(':not(.override)'),
      `${selector.trim()} hides the override box on inheriting rows`,
    );
  }
});

check('defaultFor seeds a value for every field type with a null fallback', () => {
  // Checking an override box calls defaultFor(field, inherited); when the
  // inherited value is null — as it is for the font sub-fields, whose
  // CONCRETE defaults are null — the switch's default branch returned null,
  // so the field stayed unset and the box unchecked itself on re-render.
  const source = read('ui/theme.js');
  const body = source.slice(source.indexOf('function defaultFor'));
  for (const type of ['fontfamily', 'weight', 'fontstyle']) {
    assert(
      body.includes(`case '${type}':`),
      `defaultFor has no case for '${type}', so its override box can never stick`,
    );
  }
});

check('the rich-text editor covers every StyleDelta field it does not deliberately omit', () => {
  // The sidebar's richtext node edits StyleDelta entries field by field, so
  // a field added to the struct on the Rust side silently vanishes from the
  // UI unless RICH_TEXT_FIELDS lists it — or the omission is deliberate.
  const source = read('ui/theme.js');
  const start = source.indexOf('const RICH_TEXT_FIELDS');
  const block = source.slice(start, source.indexOf('];', start));
  const covered = new Set([...block.matchAll(/key: '([a-z_]+)'/g)].map((m) => m[1]));
  const omitted = new Set(['skip_inherit']);
  const styleDeltaFields = [
    'family',
    'weight',
    'italic',
    'width',
    'size',
    'color',
    'tracking',
    'underline',
    'strikethrough',
    'baseline',
    'text_stroke',
    'text_stroke_width',
    'features',
    'lineheight',
    'align',
    'text_direction',
    'indent',
    'hanging',
    'margin',
    'padding',
    'background',
    'border_color',
    'border_width',
    'border_radius',
    'border_type',
    'bullet',
    'filter',
    'skip_inherit',
  ];
  for (const field of styleDeltaFields) {
    assert(
      covered.has(field) || omitted.has(field),
      `StyleDelta.${field} is neither editable in RICH_TEXT_FIELDS nor deliberately omitted`,
    );
  }
});

check('the labels list shows only the active scope', () => {
  // label_slots answers every scope's drawn labels — the overlay needs
  // them, since clicking one switches scope — but an unfiltered sidebar
  // list reads as a patch owning its neighbor's title ("reading" listed
  // under the trend chart). renderLabelsList must filter to this.scope.
  const source = read('ui/theme.js');
  const body = source.slice(
    source.indexOf('renderLabelsList(slots) {'),
    source.indexOf('sessionPointer(event, slot) {'),
  );
  assert(
    body.includes("this.scope === 'document' ? null : this.scope") &&
      body.includes('(slot.scope ?? null) !== active'),
    'renderLabelsList no longer filters the list to the active scope',
  );
});

check('the scope highlight survives a frame in flight', () => {
  // scope_rect answers null while an edit's replacement frame is in
  // flight (the pick index was dropped, the new one not yet recorded).
  // updateHighlight must keep its last geometry on a null answer —
  // hiding instead blinks the dim off and on once per keystroke during
  // label editing, whose every op writes through.
  const source = read('ui/theme.js');
  const body = source.slice(
    source.indexOf('async updateHighlight()'),
    source.indexOf('snapshot() {'),
  );
  const hides = body.match(/this\.highlight\.hidden = true/g) ?? [];
  assert(
    body.includes('if (!rect) return;') && hides.length === 1,
    'updateHighlight hides the dimming on a null scope_rect again',
  );
});

check('a press inside the format bar never ends the label session', () => {
  // WebKit's stepper takes the size field's focus without making it the
  // active element, so a spinner click blurs the session input with
  // document.activeElement outside the bar — which the blur handler
  // reads as clicking away, ending the session and dropping the
  // selection. The handler must also yield to a tracked pointer press
  // that began inside the bar.
  const source = read('ui/theme.js');
  const body = source.slice(
    source.indexOf("input.addEventListener('blur'"),
    source.indexOf('async handleEditClick'),
  );
  assert(
    body.includes('this.barPointerDown') && source.includes('barPointerDown = true'),
    'the blur handler ends the session on a format-bar press again',
  );
});

check('the label colour names match the markdown parser’s set', () => {
  // The label colour picker offers CSS colour names because a markdown
  // colour span resolves exactly agalma's css_color table — a name the
  // parser rejects would be a swatch that applies nothing, and a name
  // it adds would never be offered. Keep the two in lockstep.
  const source = read('ui/theme.js');
  const css = agalmaFile('src/css.rs');
  if (css === null) return;
  const arms = css.slice(css.indexOf('match n.as_str()'), css.indexOf('_ => None'));
  const rust = new Set([...arms.matchAll(/"([a-z]+)"/g)].map((m) => m[1]));
  const jsSection = source.slice(
    source.indexOf('const CSS_COLOR_NAMES'),
    source.indexOf('];', source.indexOf('const CSS_COLOR_NAMES')),
  );
  const js = new Set([...jsSection.matchAll(/'([a-z]+)'/g)].map((m) => m[1]));
  const missing = [...rust].filter((n) => !js.has(n));
  const extra = [...js].filter((n) => !rust.has(n));
  assert(
    missing.length === 0 && extra.length === 0,
    `CSS_COLOR_NAMES drifts from css_color: missing ${missing}, extra ${extra}`,
  );
});

check('the label colour popover offers the palette as @ spellings', () => {
  // A `{@name …}` span resolves against the theme palette at render
  // time, so the label colour popover offers the palette the theme
  // picker's way — a swatch grid — but commits the `@name` spelling.
  // The seam has three parts, and each fails silently: the grid gone
  // leaves no way to apply a palette colour, a `.name` spelling would
  // look up the style sheet instead, and a session that stops
  // recognising `@` heads would render the source literally.
  const source = read('ui/theme.js');
  const start = source.indexOf('labelColorPickerBody(box');
  const body = source.slice(start, start + 4000);
  assert(body.includes('tpick-swatches'), 'label color popover lost its palette swatch grid');
  assert(body.includes('`@${name}`'), 'palette swatches no longer commit `@name` spellings');
  assert(
    body.includes("mousedown', (event) => event.preventDefault()"),
    'a palette swatch press must keep focus on the session input, or the blur ends the session before the commit lands',
  );
  assert(
    source.includes('function paletteSpellingHex'),
    'no @-spelling resolution for the swatches and the worn tint',
  );
  const session = read('src/render/session.rs');
  assert(
    session.includes("strip_prefix('@')"),
    'the session no longer recognises an @ palette colour head',
  );
  // The render-time resolution lives in the graphe sibling checkout,
  // which CI does not have — the check is a no-op there rather than a
  // false alarm.
  const graphePath = join(root, '../../../graphe/src/parser.rs');
  if (existsSync(graphePath)) {
    assert(
      readFileSync(graphePath, 'utf8').includes("strip_prefix('@')"),
      'graphe no longer parses an @ palette colour selector',
    );
  }
});

check('the class menu’s reserved selectors match agalma’s sheet', () => {
  // The class menu offers the style sheet's *custom* classes, computed
  // as its entries minus RESERVED_SHEET_KEYS — a reserved name the list
  // misses would be offered as if custom, and a name reserved in agalma
  // but absent here would hide a genuinely custom class. Keep the two
  // in lockstep.
  const source = read('ui/theme.js');
  const sheet = agalmaFile('src/rich/sheet.rs');
  if (sheet === null) return;
  const rust = new Set(
    [...sheet.matchAll(/^\s*"([a-z_0-9]+)",$/gm)].map((m) => m[1]),
  );
  const jsSection = source.slice(
    source.indexOf('const RESERVED_SHEET_KEYS'),
    source.indexOf(']);', source.indexOf('const RESERVED_SHEET_KEYS')),
  );
  const js = new Set([...jsSection.matchAll(/'([a-z_0-9]+)'/g)].map((m) => m[1]));
  const missing = [...rust].filter((n) => !js.has(n));
  const extra = [...js].filter((n) => !rust.has(n));
  assert(
    missing.length === 0 && extra.length === 0,
    `RESERVED_SHEET_KEYS drifts from agalma's sheet: missing ${missing}, extra ${extra}`,
  );
});

check('the class section reads the document sheet, not the scope override', () => {
  // In a patch scope `this.theme` is the sparse override, which starts
  // empty — a class list built from it shows nothing the moment the
  // user clicks into a patch's label. The sheet is document-global, so
  // syncClassSection must read `this.documentTheme` (layering any
  // override entries on top).
  const source = read('ui/theme.js');
  const body = source.slice(
    source.indexOf('syncClassSection() {'),
    source.indexOf('setBarEnabled(on) {'),
  );
  assert(
    body.includes('this.documentTheme'),
    'syncClassSection reads the scope theme again — the list empties in a patch scope',
  );
});

check('the sidebar sections follow the theme YAML document order', () => {
  // The theme tree is a learning aid for hand-authoring theme files: its
  // top-level sections are the file's top-level keys in the file's order
  // (palette, scales, the root elements — with the markdown stylesheet —
  // the chrome keys, then plot and table), and `plot` nests what the file
  // nests there. Reordering either breaks the carryover.
  const source = read('ui/theme.js');
  assert(
    source.includes('sections.push(palette, scales, roots, chrome, plot, table)'),
    'the top-level section order no longer mirrors the YAML document',
  );
  assert(
    source.includes('plot.children.push(panel, axis, legend, strip, geom)'),
    'the plot section no longer nests panel / axis / legend / strip / geom',
  );
});

check('the color picker re-binds to its chip across re-renders', () => {
  // The picker lives outside the tree so an edit's re-render can't destroy
  // it, and its commits re-read the chip the key finds in the fresh tree —
  // the two halves of that contract are the chip carrying data-color-key
  // and the picker never holding value/commit closures of its own.
  const source = read('ui/theme.js');
  assert(
    source.includes('chip.dataset.colorKey = opts.key'),
    'color chips no longer carry the data-color-key the picker re-finds them by',
  );
  assert(
    source.includes('chip._ctl.commit(trailSet(chip._ctl.value, this.picker.trail, next))'),
    'picker commits no longer re-read the fresh chip’s value and commit',
  );
  // editor() plus the per-side borders editor, which fieldRow invokes
// directly; editor()'s own `return this.sidesEditor(` dispatch is not a
// call site.
const editorCalls = source.match(/(?<!return )this\.(editor|sidesEditor)\(/g) ?? [];
  const keyedCalls = source.match(/key: `(field|rich|named|seq|scalar):/g) ?? [];
  // Call sites whose field set provably excludes the chip-edited types mark
  // themselves `// no-chip`.
  const noChipCalls = source.match(/\/\/ no-chip/g) ?? [];
  assert(
    editorCalls.length === keyedCalls.length + noChipCalls.length,
    `${editorCalls.length - keyedCalls.length - noChipCalls.length} editor() call site(s) pass no chip key`,
  );
});

check('the YAML editor’s vendored bundle exports what the UI uses', () => {
  const bundle = read('ui/vendor/codemirror-yaml.js');
  // The names the UI takes off the kit, `kit.X` — theme.js builds the
  // editor, yaml-schema.js the assist — against the bundle's own
  // export list, minified aliases and all.
  const used = new Set(
    ['ui/theme.js', 'ui/yaml-schema.js'].flatMap((file) =>
      [...read(file).matchAll(/kit\.(\w+)/g)].map((match) => match[1]),
    ),
  );
  assert(used.size > 0, 'nothing uses the CodeMirror kit — the check lost its anchor');
  for (const name of used) {
    assert(
      new RegExp(`as ${name}[},]`).test(bundle),
      `the UI uses kit.${name}, which codemirror-yaml.js does not export`,
    );
  }
});

// ─── Reporting ──────────────────────────────────────────────────────────────

async function check_async(name, run) {
  try {
    await run();
    checks.push(name);
  } catch (error) {
    failures.push(`${name}: ${error.message}`);
  }
}

for (const name of checks) console.log(`  ok  ${name}`);
for (const failure of failures) console.error(`FAIL  ${failure}`);
console.log(
  `\n${checks.length} check${checks.length === 1 ? '' : 's'} passed, ${failures.length} failed`,
);
process.exit(failures.length === 0 ? 0 : 1);
