// Schema-driven linting, completion and hover for the sidebar's YAML
// editor, built directly on the agalma theme format's JSON Schema — no
// language server. The schema arrives from Rust (`theme_yaml_schema`,
// agalma's `theme_schema_json`), a duck-typed interpreter validates
// the parsed document for linting (see "Validation" below for why not
// ajv), and completion/hover walk the schema alongside the YAML CST
// (`parseDocument` from the `yaml` package, which preserves source
// ranges) to answer "what keys/values fit here" and "what does this
// slot mean".
//
// The schema stays deliberately simple — local `#/definitions/...`
// refs, `anyOf` alternatives, `properties` / `items` /
// `additionalProperties` — and a Rust test
// (`the_schema_stays_within_the_yaml_editors_keyword_subset`) fails if
// the generator ever emits a keyword this file doesn't walk. Semantic
// rules the schema can't express (named-color resolution, blank
// conflicts) remain loader errors, reported by the Rust apply path.

const { invoke } = window.__TAURI__.core;

// The schema is a fact about the format: fetched once per app run and
// shared by every editor instance.
let schemaPromise = null;

// The vendored bundle's CST parser and node predicates, bound by
// schemaExtensions — the bundle loads lazily with the editor, so
// nothing here may touch it before then.
let parseYaml = null;
let isMap = null;
let isSeq = null;

/** Fetch and parse the theme schema, memoized once it succeeds — a
 *  failure is forgotten, so the next editor asks again. */
function loadSchema() {
  schemaPromise ??= invoke('theme_yaml_schema')
    .then((text) => JSON.parse(text))
    .catch((error) => {
      schemaPromise = null;
      throw error;
    });
  return schemaPromise;
}

/** The CodeMirror extensions the schema enables: a linter with its
 *  gutter, hover tooltips, completion registered as language data
 *  (so basicSetup's autocompletion picks it up), and the trigger that
 *  opens it — autocompletion fires on word characters alone, so the
 *  `:` and `: ` that start a YAML value would open nothing on their
 *  own. `warn` hears about it when the schema can't be had and the
 *  editor falls back to server-side apply errors alone. */
export async function schemaExtensions(kit, warn = () => {}) {
  try {
    const schema = await loadSchema();
    parseYaml ??= kit.parseDocument;
    isMap ??= kit.isMap;
    isSeq ??= kit.isSeq;
    return [
      kit.linter(schemaLinter(schema), { delay: 400 }),
      kit.lintGutter(),
      kit.hoverTooltip(schemaHover(schema)),
      kit.yamlLanguage.data.of({ autocomplete: schemaCompletion(schema) }),
      // Enter never commits a completion — in YAML it usually means
      // "open the nested mapping", and the popup opens eagerly after
      // ':' — and the newline it inserts carries the line's
      // indentation, two spaces deeper when the line ends in a key's
      // colon (lang-yaml's own indenter only continues indentation,
      // never nests). Tab commits; arrows navigate. Highest
      // precedence, to beat basicSetup's completion keymap.
      kit.Prec.highest(
        kit.keymap.of([
          {
            key: 'Enter',
            run: (view) => {
              kit.closeCompletion(view);
              // Multi-cursor keeps the default behavior; the
              // indentation math below is per-cursor otherwise.
              if (view.state.selection.ranges.length > 1) return false;
              const { head } = view.state.selection.main;
              const line = view.state.doc.lineAt(head);
              const base = /^ */.exec(line.text)[0];
              const extra = /:\s*$/.test(line.text.slice(0, head - line.from)) ? '  ' : '';
              const insert = `\n${base}${extra}`;
              view.dispatch({
                changes: { from: head, insert },
                selection: { anchor: head + insert.length },
                scrollIntoView: true,
                userEvent: 'input',
              });
              // A key's colon opened a mapping: offer its keys
              // immediately on the new line.
              if (extra) kit.startCompletion(view);
              return true;
            },
          },
          { key: 'Tab', run: kit.acceptCompletion },
        ]),
      ),
      kit.EditorView.updateListener.of((update) => {
        if (!update.docChanged) return;
        let trigger = false;
        update.changes.iterChanges((fromA, toA, fromB, toB, inserted) => {
          const text = inserted.toString();
          if (text.endsWith(':') || text.endsWith(': ')) trigger = true;
        });
        if (trigger) kit.startCompletion(update.view);
      }),
    ];
  } catch (error) {
    console.warn('theme schema unavailable, YAML assist disabled:', error);
    warn(`YAML schema assistance is unavailable: ${error?.message ?? error}`);
    return [];
  }
}

// ─── Schema walking ─────────────────────────────────────────────────

/** Follow a local `#/definitions/...` ref chain to its target. */
function resolve(schema, root, seen = new Set()) {
  while (schema && typeof schema === 'object' && typeof schema.$ref === 'string') {
    const ref = schema.$ref;
    if (!ref.startsWith('#/') || seen.has(ref)) return schema;
    seen.add(ref);
    schema = ref
      .split('/')
      .slice(1)
      .reduce((node, key) => node?.[key], root);
  }
  return schema;
}

/** The leaf branches of a schema: refs resolved, `anyOf` flattened.
 *  A branch's own `anyOf` belongs to the alternatives, so nothing
 *  above the branch (its siblings' shared keys) is lost — the
 *  generator emits `anyOf` at leaf scalars. The parent's description
 *  carries onto branches lacking one: it documents the slot, not the
 *  alternative. */
function branches(root, schema, out = []) {
  const s = resolve(schema, root);
  if (!s || typeof s !== 'object') return out;
  if (Array.isArray(s.anyOf)) {
    for (const sub of s.anyOf) {
      const resolved = resolve(sub, root);
      if (resolved && s.description && !resolved.description) {
        branches(root, { ...resolved, description: s.description }, out);
      } else {
        branches(root, sub, out);
      }
    }
  } else {
    out.push(s);
  }
  return out;
}

/** Every branch that could describe the value at `path` (key names,
 *  numeric indices into sequences). Empty when no branch fits. */
function candidatesAt(root, path) {
  let candidates = branches(root, root);
  for (const segment of path) {
    const next = [];
    for (const candidate of candidates) {
      if (typeof segment === 'number') {
        next.push(...branches(root, candidate.items));
      } else {
        next.push(...branches(root, candidate.properties?.[segment]));
        if (candidate.additionalProperties && typeof candidate.additionalProperties === 'object') {
          next.push(...branches(root, candidate.additionalProperties));
        }
      }
    }
    candidates = next;
  }
  return candidates;
}

// ─── CST walking ────────────────────────────────────────────────────

/** Where `offset` sits in the document: `{kind: 'key', path, map}` on
 *  a key position (typed or new — a blank line inside a mapping is a
 *  new key at that mapping's path), `{kind: 'value', path, valuePath}`
 *  inside a pair's value. Hover uses this; completion works from
 *  indentation instead, because a half-typed key attaches to the
 *  wrong CST level. */
function contextAt(doc, offset) {
  const result = { kind: 'key', path: [], map: null, key: null };
  let node = doc.contents;
  const path = [];
  while (isMap(node) || isSeq(node)) {
    if (isMap(node)) {
      result.kind = 'key';
      result.path = [...path];
      result.map = node;
      result.key = null;
      let descended = false;
      for (const pair of node.items) {
        const keyNode = pair.key;
        const valueNode = pair.value;
        if (!keyNode) continue;
        const keyName = keyNode.value;
        if (offset >= keyNode.range[0] && offset <= keyNode.range[1]) {
          result.key = keyName;
          result.keyRange = keyNode.range;
          return result;
        }
        if (offset <= keyNode.range[1]) continue;
        if (valueNode && offset <= valueNode.range[2]) {
          if (isMap(valueNode) || isSeq(valueNode)) {
            path.push(keyName);
            node = valueNode;
            descended = true;
          } else {
            result.kind = 'value';
            result.key = keyName;
            result.valuePath = [...path, keyName];
            result.valueRange = valueNode.range;
          }
          return result;
        }
        // A pair whose value is missing entirely: past the key is the
        // value position, whatever the offset.
        if (!valueNode) {
          result.kind = 'value';
          result.key = keyName;
          result.valuePath = [...path, keyName];
          result.valueRange = null;
          return result;
        }
      }
      if (!descended) return result;
    } else {
      // A sequence: the index identifies the item; only mappings and
      // sequences of them get deeper paths.
      let descended = false;
      for (let index = 0; index < node.items.length; index++) {
        const item = node.items[index];
        if (!item?.range || offset > item.range[2]) continue;
        if (isMap(item) || isSeq(item)) {
          path.push(index);
          node = item;
          descended = true;
        } else {
          result.kind = 'value';
          result.path = [...path];
          result.valuePath = [...path, index];
          result.valueRange = item.range;
        }
        break;
      }
      if (!descended) return result;
    }
  }
  return result;
}

// ─── Validation ─────────────────────────────────────────────────────
//
// No ajv: it compiles validators with `new Function`, which the
// webview's CSP (no unsafe-eval) refuses. The schema's keyword subset
// is small — the same set the Rust audit test guards — so an
// interpreter is both the CSP-safe and the smaller answer.

/** JSON equality for the scalars and containers const/enum compare. */
function jsonEqual(a, b) {
  if (a === b) return true;
  if (typeof a !== 'object' || typeof b !== 'object' || a === null || b === null) return false;
  if (Array.isArray(a) !== Array.isArray(b)) return false;
  if (Array.isArray(a)) {
    return a.length === b.length && a.every((value, index) => jsonEqual(value, b[index]));
  }
  const keys = Object.keys(a);
  return keys.length === Object.keys(b).length && keys.every((key) => jsonEqual(a[key], b[key]));
}

const isPlainObject = (value) =>
  typeof value === 'object' && value !== null && !Array.isArray(value);

/** How actionable each failure keyword is; at a path with several —
 *  the normal shape of an `anyOf` whose branches all fail — only the
 *  best-ranked are reported. */
const ERROR_RANK = { additionalProperties: 0, required: 0, enum: 1, pattern: 1, const: 2, type: 3 };

/** The best-ranked error at each path in `errors`, with
 *  `description` filling in for errors that carry none — a slot's
 *  description documents it, not whichever branch failed. */
function bestErrors(errors, description) {
  const byPath = new Map();
  for (const error of errors) {
    const key = JSON.stringify(error.path);
    const list = byPath.get(key) ?? [];
    list.push(error);
    byPath.set(key, list);
  }
  const out = [];
  for (const list of byPath.values()) {
    const best = Math.min(...list.map((error) => ERROR_RANK[error.keyword] ?? 1));
    for (const error of list) {
      if ((ERROR_RANK[error.keyword] ?? 1) !== best) continue;
      out.push({ ...error, description: error.description ?? description });
    }
  }
  return out;
}

// Compiled schema patterns by source; null for one JS cannot compile.
const patternCache = new Map();

/** The schema pattern compiled once, or null when it is not a valid JS
 *  regular expression. */
function compiledPattern(source) {
  if (!patternCache.has(source)) {
    let pattern = null;
    try {
      pattern = new RegExp(source);
    } catch {
      // Left null: the check is skipped, the rest of the pass stands.
    }
    patternCache.set(source, pattern);
  }
  return patternCache.get(source);
}

/** Validate `data` against the schema, answering `{path, keyword,
 *  message, description?}` entries. Duck-typed: `properties`,
 *  `items`, `pattern` and friends apply whenever the value is of the
 *  shape they govern, so a branch that never declares `type` still
 *  checks what it can; `type` is enforced only where declared. */
function validateValue(root, schema, data, path = [], out = []) {
  const s = resolve(schema, root);
  if (!s || typeof s !== 'object') return out;

  if (Array.isArray(s.anyOf)) {
    const branchErrors = s.anyOf.map((sub) => validateValue(root, sub, data, path, []));
    if (!branchErrors.some((errors) => errors.length === 0)) {
      out.push(...bestErrors(branchErrors.flat(), s.description));
    }
    return out;
  }

  if ('const' in s && !jsonEqual(data, s.const)) {
    out.push({
      path,
      keyword: 'const',
      message: `must be ${yamlToken(s.const)}`,
      description: s.description,
    });
  }
  if (Array.isArray(s.enum) && !s.enum.some((value) => jsonEqual(value, data))) {
    out.push({
      path,
      keyword: 'enum',
      message: `must be one of: ${s.enum.map(yamlToken).join(', ')}`,
      description: s.description,
    });
  }
  if (s.type !== undefined) {
    const ok = {
      object: isPlainObject,
      array: Array.isArray,
      string: (v) => typeof v === 'string',
      number: (v) => typeof v === 'number',
      integer: (v) => Number.isInteger(v),
      boolean: (v) => typeof v === 'boolean',
      null: (v) => v === null,
    }[s.type]?.(data);
    if (ok === false) {
      out.push({
        path,
        keyword: 'type',
        message: `must be ${s.type}`,
        description: s.description,
      });
      // A wrongly-shaped value can produce nothing useful below.
      return out;
    }
  }

  if (isPlainObject(data)) {
    const properties = s.properties ?? {};
    // Own keys only, on both sides: `in` would see Object.prototype, so
    // a key like `constructor` would pass as a declared property.
    for (const [key, sub] of Object.entries(properties)) {
      if (Object.hasOwn(data, key)) validateValue(root, sub, data[key], [...path, key], out);
    }
    for (const key of s.required ?? []) {
      if (!Object.hasOwn(data, key)) {
        out.push({ path, keyword: 'required', message: `missing required key \`${key}\`` });
      }
    }
    for (const key of Object.keys(data)) {
      if (Object.hasOwn(properties, key)) continue;
      if (s.additionalProperties === false) {
        out.push({
          path,
          keyword: 'additionalProperties',
          key,
          message: `unknown key \`${key}\``,
          description: s.description,
        });
      } else if (isPlainObject(s.additionalProperties)) {
        validateValue(root, s.additionalProperties, data[key], [...path, key], out);
      }
      if (isPlainObject(s.propertyNames)) {
        validateValue(root, s.propertyNames, key, path, out);
      }
    }
    const count = Object.keys(data).length;
    if (s.minProperties !== undefined && count < s.minProperties) {
      out.push({ path, keyword: 'minProperties', message: `must have at least ${s.minProperties} keys` });
    }
    if (s.maxProperties !== undefined && count > s.maxProperties) {
      out.push({ path, keyword: 'maxProperties', message: `must have at most ${s.maxProperties} keys` });
    }
  }
  if (Array.isArray(data)) {
    if (s.items !== undefined) {
      data.forEach((item, index) => validateValue(root, s.items, item, [...path, index], out));
    }
    if (s.minItems !== undefined && data.length < s.minItems) {
      out.push({ path, keyword: 'minItems', message: `must have at least ${s.minItems} items` });
    }
    if (s.maxItems !== undefined && data.length > s.maxItems) {
      out.push({ path, keyword: 'maxItems', message: `must have at most ${s.maxItems} items` });
    }
  }
  if (typeof data === 'string' && s.pattern !== undefined) {
    // A pattern JS cannot compile checks nothing rather than throwing,
    // which would discard every other diagnostic of the pass.
    const pattern = compiledPattern(s.pattern);
    if (pattern && !pattern.test(data)) {
      out.push({
        path,
        keyword: 'pattern',
        message: `must match pattern ${s.pattern}`,
        description: s.description,
      });
    }
  }
  if (typeof data === 'number') {
    if (s.minimum !== undefined && data < s.minimum) {
      out.push({ path, keyword: 'minimum', message: `must be >= ${s.minimum}` });
    }
    if (s.maximum !== undefined && data > s.maximum) {
      out.push({ path, keyword: 'maximum', message: `must be <= ${s.maximum}` });
    }
  }
  return out;
}

// ─── Linting ────────────────────────────────────────────────────────

/** A linter source: YAML syntax errors from the CST parser first
 *  (schema validation against a broken document would only mislead),
 *  then schema validation mapped back onto CST node ranges. */
function schemaLinter(schema) {
  return (view) => {
    const text = view.state.doc.toString();
    const doc = parseYaml(text, { prettyErrors: false });
    const diagnostics = [];
    for (const error of doc.errors) {
      const [from, to = from + 1] = error.pos ?? [0, 1];
      diagnostics.push({ from, to: Math.max(to, from + 1), severity: 'error', message: error.message });
    }
    if (doc.errors.length === 0 && doc.contents) {
      let data;
      try {
        data = doc.toJS();
      } catch {
        data = undefined; // Alias cycles and friends — doc.errors stays quiet about them.
      }
      if (data !== undefined) {
        for (const error of validateValue(schema, schema, data)) {
          diagnostics.push(schemaDiagnostic(doc, error));
        }
      }
    }
    diagnostics.sort((a, b) => a.from - b.from || a.to - b.to);
    return diagnostics;
  };
}

/** One validation error as a CodeMirror diagnostic, positioned on the
 *  CST node its path names (or the offending key, for an
 *  additional-property error). Pattern and additional-property
 *  failures append the schema's description — "must match pattern"
 *  alone is opaque for the micro-grammar scalars. */
function schemaDiagnostic(doc, error) {
  let node = error.path.length === 0 ? doc.contents : doc.getIn(error.path, true);
  if (error.keyword === 'additionalProperties' && isMap(node)) {
    const pair = node.items.find((p) => p.key?.value === error.key);
    if (pair?.key) node = pair.key;
  }
  const range = node?.range ?? doc.contents?.range ?? [0, 1, 1];
  let message = error.message;
  if (error.description && (error.keyword === 'pattern' || error.keyword === 'additionalProperties')) {
    message = `${message} — ${error.description}`;
  }
  return {
    from: range[0],
    to: Math.max(range[1], range[0] + 1),
    severity: 'error',
    message,
  };
}

// ─── Completion ─────────────────────────────────────────────────────

/** A scalar as a YAML token: plain when it can be, quoted otherwise. */
function yamlToken(value) {
  if (typeof value === 'string') {
    return /^[A-Za-z0-9_.-]+$/.test(value) ? value : JSON.stringify(value);
  }
  return String(value);
}

/** The start of the partial word before `pos`: key characters in key
 *  position, anything but structural punctuation in value position. */
function wordStart(line, pos) {
  const before = line.text.slice(0, pos - line.from);
  const match = /[^\s"'[\]{},:]*$/.exec(before);
  return pos - match[0].length;
}

/** The key path of the mapping `line` sits in, derived from
 *  indentation alone: a stack walk over the lines above, pushing each
 *  key shallower than the last. Robust mid-typing, where the CST
 *  attaches a half-written key to the wrong level; flow mappings and
 *  multiline scalars defeat it, and completion simply degrades
 *  there. */
function indentPath(doc, line) {
  let indent = /^ */.exec(line.text)[0].length;
  const path = [];
  for (let n = line.number - 1; n >= 1 && indent > 0; n--) {
    const match = /^(\s*)([^#\s:][^:]*?)\s*:/.exec(doc.line(n).text);
    if (!match || match[1].length >= indent) continue;
    path.unshift(match[2]);
    indent = match[1].length;
  }
  return path;
}

/** The keys already present at `line`'s own indentation level, upward
 *  to the mapping's first line — the siblings a new key must not
 *  repeat. */
function siblingKeys(doc, line) {
  const indent = /^ */.exec(line.text)[0].length;
  const keys = new Set();
  for (let n = line.number - 1; n >= 1; n--) {
    const text = doc.line(n).text;
    if (text.trim() === '') continue;
    const lineIndent = /^ */.exec(text)[0].length;
    if (lineIndent < indent) break;
    if (lineIndent > indent) continue;
    const match = /^ *([^#\s:][^:]*?)\s*:/.exec(text);
    if (match) keys.add(match[1]);
  }
  return keys;
}

/** The completion source. A line holding only a (partial) key gets
 *  the properties the schema allows at the cursor's indentation path,
 *  minus the siblings already present; a position after `key:` gets
 *  the enum / const / boolean values that slot allows. */
function schemaCompletion(root) {
  return (context) => {
    const line = context.state.doc.lineAt(context.pos);
    const before = line.text.slice(0, context.pos - line.from);
    const from = wordStart(line, context.pos);
    const seen = new Set();
    const options = [];

    const valueMatch = /^ *([^#\s:][^:]*?):\s*\S*$/.exec(before);
    if (valueMatch) {
      const path = [...indentPath(context.state.doc, line), valueMatch[1]];
      // Accepting right after the colon still needs the separating
      // space: `title:` + `blank` is `title: blank`.
      const needsSpace =
        from > line.from && context.state.sliceDoc(from - 1, from) === ':' ? ' ' : '';
      for (const candidate of candidatesAt(root, path)) {
        const description = candidate.description;
        const push = (value) => {
          const label = yamlToken(value);
          if (seen.has(label)) return;
          seen.add(label);
          options.push({ label, type: 'constant', info: description, apply: needsSpace + label });
        };
        if (Array.isArray(candidate.enum)) candidate.enum.forEach(push);
        if ('const' in candidate) push(candidate.const);
        if (candidate.type === 'boolean') {
          push(true);
          push(false);
        }
      }
      return options.length === 0 ? null : { from, options };
    }

    const path = indentPath(context.state.doc, line);
    const existing = siblingKeys(context.state.doc, line);
    for (const candidate of candidatesAt(root, path)) {
      for (const [name, sub] of Object.entries(candidate.properties ?? {})) {
        if (seen.has(name) || existing.has(name)) continue;
        seen.add(name);
        options.push({
          label: name,
          type: 'property',
          info: resolve(sub, root)?.description,
          apply: `${name}: `,
        });
      }
    }
    return options.length === 0 ? null : { from, options };
  };
}

// ─── Hover ──────────────────────────────────────────────────────────

/** The hover source: the schema's description of the key or value
 *  under the cursor. */
function schemaHover(root) {
  return (view, pos) => {
    const doc = parseYaml(view.state.doc.toString());
    const at = contextAt(doc, pos);
    let description = null;
    let range = null;
    if (at.kind === 'key' && at.key != null) {
      for (const candidate of candidatesAt(root, at.path)) {
        description = resolve(candidate.properties?.[at.key], root)?.description;
        if (description) break;
      }
      range = at.keyRange;
    } else if (at.kind === 'value' && at.valueRange) {
      description = candidatesAt(root, at.valuePath)
        .map((candidate) => candidate.description)
        .find(Boolean);
      range = at.valueRange;
    }
    if (!description || !range) return null;
    return {
      pos: range[0],
      end: range[1],
      above: true,
      create: () => {
        const dom = document.createElement('div');
        dom.className = 'cm-yaml-hover';
        dom.textContent = description;
        return { dom };
      },
    };
  };
}
