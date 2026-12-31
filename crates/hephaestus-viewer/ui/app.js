// Boot and wiring, for one window showing one document.
//
// Everything that is a policy decision rather than a picture lives here: what
// opening means, what the menu items do, and what the export dialog asks for.
//
// There is no tab strip and no notion of a document other than *this* one.
// Opening a second file opens a second window — which on macOS AppKit groups
// into a real tab bar, since every window carries the same tabbing identifier.
// So the code that used to switch between canvases is gone rather than hidden:
// a window's document is fixed for its whole life, and Rust reads it off the
// window rather than taking it as an argument.

import { PlotView } from './view.js';
import { ThemePanel } from './theme.js';

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const { getCurrentWebview } = window.__TAURI__.webview;
const { getCurrentWindow } = window.__TAURI__.window;

/** Whether the menu's own accelerators fire, which is macOS only. */
const APPLE = navigator.userAgent.includes('Mac OS X');

/** Largest side a rasterized export can have, from the crate's own limit. */
const MAX_EXPORT_PX = 16384;

/** Compression choices per format, default first — these are the core
 *  writers' own options (`PngCompression`, `TiffCompression`). WebP's
 *  writer takes no knobs and the vector formats compress nothing, so
 *  neither gets the row. */
const COMPRESSION = {
  png: [
    ['balanced', 'Balanced (default)'],
    ['fast', 'Fast'],
    ['small', 'Small'],
    ['none', 'None'],
  ],
  tiff: [
    ['deflate', 'Deflate (default)'],
    ['lzw', 'LZW'],
    ['packbits', 'PackBits'],
    ['none', 'None'],
  ],
};

const dom = {
  plot: document.getElementById('plot'),
  empty: document.getElementById('empty'),
  banner: document.getElementById('banner'),
  bannerText: document.getElementById('banner-text'),
  bannerClose: document.getElementById('banner-close'),
  drop: document.getElementById('drop'),
  toast: document.getElementById('toast'),
  openEmpty: document.getElementById('open-empty'),
  dialog: document.getElementById('export-dialog'),
  form: document.getElementById('export-form'),
  closeDialog: document.getElementById('close-dialog'),
  closeHeading: document.getElementById('close-heading'),
  closeForm: document.getElementById('close-form'),
  closeDiscard: document.getElementById('close-discard'),
  closeCancel: document.getElementById('close-cancel'),
  format: document.getElementById('format'),
  width: document.getElementById('width'),
  height: document.getElementById('height'),
  unit: document.getElementById('unit'),
  dpi: document.getElementById('dpi'),
  dpiField: document.getElementById('dpi-field'),
  quality: document.getElementById('quality'),
  qualityField: document.getElementById('quality-field'),
  compression: document.getElementById('compression'),
  compressionField: document.getElementById('compression-field'),
  svgFields: document.getElementById('svg-fields'),
  outlineText: document.getElementById('outline-text'),
  embedFonts: document.getElementById('embed-fonts'),
  all: document.getElementById('export-all'),
  go: document.getElementById('export-go'),
  note: document.getElementById('export-note'),
  resizeDialog: document.getElementById('resize-dialog'),
  resizeForm: document.getElementById('resize-form'),
  resizeWidth: document.getElementById('resize-width'),
  resizeHeight: document.getElementById('resize-height'),
  resizeUnit: document.getElementById('resize-unit'),
  resizeNote: document.getElementById('resize-note'),
  resizeCancel: document.getElementById('resize-cancel'),
  cancel: document.getElementById('export-cancel'),
};

/** What this window shows, or `null` while it shows nothing. */
let current = null;
let dark = false;
let toastTimer = null;

const view = new PlotView(dom.plot, {
  onError: (text) => warn(text),
  // A fresh frame is fresh geometry: the scope highlight and the label
  // overlays re-query their rects against it.
  onFrame: () => {
    themePanel.updateHighlight();
    themePanel.refreshLabelSlots();
  },
});

const themePanel = new ThemePanel({
  refreshView: () => view.refresh(),
  notify: { warn, toast },
  // Live edit: send the whole theme and labels back and redraw. Both are
  // small — a few KB of JSON — so there is no per-field patch protocol.
  onApply: async (theme, labels) => {
    // Await the install: refresh() must not race the render thread, or the
    // frame can be drawn against the document that was just replaced.
    try {
      // `dirty` keeps the title's star honest: undoing every edit back to
      // the saved state clears it, even though set_* was called.
      const dirty = themePanel.isDirty;
      const scope = themePanel.scopeParam();
      await Promise.all([
        invoke('set_theme', { scope, theme, dirty }),
        invoke('set_labels', { scope, labels, dirty }),
      ]);
    } catch (error) {
      warn(String(error));
      return;
    }
    view.refresh();
    // With the YAML editor showing, the tree's only way to apply is an undo
    // or redo — and the editor still holds the text from before it, which
    // the next keystroke would apply straight back. Re-derive it from the
    // theme just installed. The editor's own applies never come through here.
    if (themePanel.yamlMode && !themePanel.yamlApplying) await themePanel.seedYaml();
  },
});

// ─── The document ───────────────────────────────────────────────────────────

/** Show `info` in this window, or nothing when it is `null`. */
function show(info) {
  current = info;
  dom.empty.hidden = info !== null;
  dom.plot.hidden = info === null;

  if (info === null) {
    view.deactivate();
    themePanel.clear();
    hideBanner();
    return;
  }
  if (info.stale) warn(`This document could not be reloaded.\n${info.stale}`);
  else hideBanner();
  view.invalidate();
  view.activate();
  themePanel.load({ fresh: true });
}

/**
 * Report whatever an open request could not do.
 *
 * The documents that *did* open become windows of their own, arranged by Rust,
 * so there is nothing for this window to do with them.
 */
function reportFailures(outcome) {
  if (!outcome || outcome.failed.length === 0) return;
  warn(outcome.failed.map((failure) => `${failure.path}\n${failure.message}`).join('\n\n'));
}

async function openDialog() {
  try {
    reportFailures(await invoke('open_dialog'));
  } catch (error) {
    warn(String(error));
  }
}

async function openPaths(paths) {
  if (paths.length === 0) return;
  try {
    reportFailures(await invoke('open_paths', { paths }));
  } catch (error) {
    warn(String(error));
  }
}

// ─── Theme ──────────────────────────────────────────────────────────────────

async function setDark(next) {
  dark = next;
  try {
    await invoke('set_dark', { dark });
  } catch (error) {
    warn(String(error));
  }
}

/** Write the document back with the edited theme (⌘S / the Save menu item).
 *  Answers whether the save happened — the close-confirm flow only closes
 *  when it did. */
async function saveTheme() {
  try {
    // Settle any pending sidebar or YAML apply first, so the file on
    // disk holds the edit the user just made — not the state from
    // 200 ms ago.
    await themePanel.flush();
    await invoke('save_document');
    themePanel.markSaved();
    toast('Saved.');
    return true;
  } catch (error) {
    warn(String(error));
    return false;
  }
}

/**
 * A click on the plot with the theme editor open filters the sidebar to the
 * element under the cursor. Rust holds the pick index for the frame on
 * screen, so the coordinates go over as CSS pixels and are scaled there.
 */
dom.plot.addEventListener('click', async (event) => {
  // An Alt-modified gesture is a drag-out, not a pick; the click that a
  // short drag still produces must not fall through to the theme editor.
  if (event.altKey) return;
  if (current === null) return;
  // In label-edit mode a bare-canvas click commits any open editing
  // session, then activates the scope under the cursor; the slot
  // overlays handle their own clicks. Label-edit mode stands alone —
  // the sidebar need not be open for it.
  if (themePanel.labelEdit) {
    if (themePanel.session) {
      themePanel.endLabelSession(true);
      return;
    }
    themePanel.handleEditClick(event.offsetX, event.offsetY);
    return;
  }
  if (!themePanel.visible) return;
  try {
    const hit = await invoke('pick_theme_element', { x: event.offsetX, y: event.offsetY });
    if (!hit) return;
    // The click names both what was hit and where it lives: scope the
    // sidebar to that patch, then filter to the element within it.
    if (hit.patch) await themePanel.setScope(hit.patch);
    if (hit.path) themePanel.focusPath(hit.path);
  } catch {
    // A stale or absent pick index answers null; anything else is not worth
    // a banner.
  }
});

// ─── Document interactions (pan / zoom) ─────────────────────────────────────

/**
 * Forward gestures to the interactions the document declares. The canvas
 * is a raster image, so the DOM recognizes clicks and drags natively —
 * unlike the wasm clients there is no gesture tracker on the Rust side to
 * feed, and the synthesized `drag` / `doubleclick` events go over beside
 * the raw stream. `interact` answers the wasm clients' flag contract:
 * bit 0 the frame is stale (re-request at the current size — no resize,
 * so a pan's frames land in the same supersession batching), bit 1 the
 * event engaged an interaction.
 */
const interact = {
  /** A drag in flight, or null: `{ originX, originY, moved }`, CSS px. */
  drag: null,
  /** Whether the cursor is over a steerable surface (drives the cursor). */
  hoverClaim: false,

  /** Send one wire event; returns the flags, 0 with no document open. */
  async send(event) {
    if (current === null) return 0;
    try {
      const flags = await invoke('interact', { event });
      if (flags & 1) view.refresh();
      return flags;
    } catch {
      return 0;
    }
  },

  /** Fire-and-forget form for high-frequency moves. */
  post(event) {
    void this.send(event);
  },
};

dom.plot.addEventListener('pointermove', (event) => {
  if (interact.drag) {
    const d = interact.drag;
    d.moved = true;
    interact.post({
      kind: 'drag',
      phase: 'move',
      x: event.offsetX,
      y: event.offsetY,
      originX: d.originX,
      originY: d.originY,
    });
  } else {
    interact
      .send({ kind: 'move', x: event.offsetX, y: event.offsetY })
      .then((flags) => {
        const claim = (flags & 2) !== 0;
        if (claim !== interact.hoverClaim) {
          interact.hoverClaim = claim;
          dom.plot.style.cursor = claim ? 'grab' : '';
        }
      });
  }
});

dom.plot.addEventListener('pointerleave', () => {
  interact.post({ kind: 'leave' });
});

dom.plot.addEventListener('pointerdown', (event) => {
  if (event.button !== 0 || event.altKey) return;
  // Claim the gesture synchronously: a canvas has no native drag of its
  // own, but suppressing selection and capturing the pointer keep the pan
  // fed wherever the cursor goes.
  event.preventDefault();
  dom.plot.setPointerCapture(event.pointerId);
  dom.plot.focus({ preventScroll: true });
  interact.drag = { originX: event.offsetX, originY: event.offsetY, moved: false };
  interact.post({ kind: 'down', button: event.button });
  interact.post({
    kind: 'drag',
    phase: 'start',
    x: event.offsetX,
    y: event.offsetY,
    originX: event.offsetX,
    originY: event.offsetY,
  });
  dom.plot.style.cursor = 'grabbing';
});

dom.plot.addEventListener('pointerup', (event) => {
  const d = interact.drag;
  if (!d) return;
  interact.drag = null;
  dom.plot.style.cursor = interact.hoverClaim ? 'grab' : '';
  interact.post({ kind: 'up', button: event.button });
  interact.post({
    kind: 'drag',
    phase: 'end',
    x: event.offsetX,
    y: event.offsetY,
    originX: d.originX,
    originY: d.originY,
  });
});

dom.plot.addEventListener('pointercancel', () => {
  const d = interact.drag;
  if (!d) return;
  interact.drag = null;
  dom.plot.style.cursor = interact.hoverClaim ? 'grab' : '';
  interact.post({ kind: 'blur' });
});

dom.plot.addEventListener('dblclick', (event) => {
  if (event.button !== 0) return;
  interact.post({ kind: 'doubleClick', x: event.offsetX, y: event.offsetY });
});

dom.plot.addEventListener(
  'wheel',
  (event) => {
    if (current === null) return;
    // ctrl+wheel is the trackpad's pinch gesture; deltaY is magnification.
    if (event.ctrlKey) {
      event.preventDefault();
      interact.post({
        kind: 'pinch',
        x: event.offsetX,
        y: event.offsetY,
        delta: -event.deltaY * 0.01,
      });
      return;
    }
    // Only a surface that steers something may keep the wheel from the
    // window's own scrolling, and only the Rust side knows which.
    void interact
      .send({
        kind: 'wheel',
        x: event.offsetX,
        y: event.offsetY,
        dx: event.deltaX,
        dy: event.deltaY,
        pixels: event.deltaMode === 0,
      })
      .then((flags) => {
        if (flags & 2) event.preventDefault();
      });
  },
  { passive: false },
);

dom.plot.addEventListener('keydown', (event) => {
  if (current === null) return;
  const modifiers =
    (event.shiftKey ? 1 : 0) |
    (event.ctrlKey ? 2 : 0) |
    (event.altKey ? 4 : 0) |
    (event.metaKey ? 8 : 0);
  void interact
    .send({ kind: 'key', down: true, key: event.key, modifiers, repeat: event.repeat })
    .then((flags) => {
      if (flags & 2) event.preventDefault();
    });
});

window.addEventListener('blur', () => {
  interact.drag = null;
  interact.post({ kind: 'blur' });
});

/**
 * Alt+drag on the canvas drags the plot out as a file — the platform's
 * vector flavor, or PNG with Shift. There is no HTML5 drag here: Tauri's
 * own drag-drop handling suppresses it, so the native drag is started
 * Rust-side and the OS owns the gesture from there.
 */
dom.plot.addEventListener('mousedown', (event) => {
  if (!event.altKey || event.button !== 0 || current === null) return;
  event.preventDefault();
  // The payloads — and so the cursor — are rendered at the view's own
  // size: what you see is what you get, and a document reflows at a new
  // size rather than scaling.
  invoke('drag_plot', {
    format: event.shiftKey ? 'png' : 'auto',
    geometry: view.size,
  }).catch((error) => warn(String(error)));
});

// ─── Window size ────────────────────────────────────────────────────────────

/** CSS pixels per unit, at the canvas's own 96-per-inch. */
const CSS_PX_PER = { in: 96, mm: 96 / 25.4, pt: 96 / 72 };

/**
 * Fill the resize dialog from the view's current size and show it. Copy and
 * drag render at the view's size, so an exact canvas size makes them
 * deterministic.
 */
function showResize() {
  if (view.size) {
    dom.resizeUnit.value = 'in';
    dom.resizeWidth.value = (view.size.width / view.size.dpi).toFixed(2);
    dom.resizeHeight.value = (view.size.height / view.size.dpi).toFixed(2);
  }
  dom.resizeNote.textContent = 'The canvas becomes exactly this size; the window grows around it.';
  dom.resizeDialog.showModal();
}

/** Resize the window by the delta between the asked-for and current canvas. */
async function runResize() {
  const perCssPx = CSS_PX_PER[dom.resizeUnit.value];
  const width = Number(dom.resizeWidth.value) * perCssPx;
  const height = Number(dom.resizeHeight.value) * perCssPx;
  if (!(width > 0 && height > 0)) {
    warn('Width and height must both be positive.');
    return;
  }
  try {
    await invoke('resize_window_by', {
      dw: width - dom.plot.clientWidth,
      dh: height - dom.plot.clientHeight,
    });
  } catch (error) {
    warn(String(error));
  }
}

// ─── Reporting ──────────────────────────────────────────────────────────────

function warn(text) {
  dom.bannerText.textContent = text;
  dom.banner.hidden = false;
}

function hideBanner() {
  dom.banner.hidden = true;
  dom.bannerText.textContent = '';
}

function toast(text) {
  dom.toast.textContent = text;
  dom.toast.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => {
    dom.toast.hidden = true;
  }, 4000);
}

// ─── Export ─────────────────────────────────────────────────────────────────

/** Fill the dialog from this document and show it. `all` pre-checks the
 *  every-document box, which is what the Export All… menu item opens. */
function showExport(all = false) {
  if (current === null && !all) return;

  dom.all.checked = all;

  // The default is what is on screen, at print resolution: device pixels
  // divided by the screen's dpi (96 × devicePixelRatio, per view.js) keeps
  // the physical size, and 300 dpi then renders that size sharper than the
  // screen does.
  if (view.size) {
    dom.unit.value = 'in';
    dom.dpi.value = '300';
    dom.width.value = (view.size.width / view.size.dpi).toFixed(2);
    dom.height.value = (view.size.height / view.size.dpi).toFixed(2);
  } else if (current && current.hint_width && current.hint_height) {
    // No frame yet: the writer's own size is the fallback — it is what the
    // plot was composed for. Hints are in points.
    dom.unit.value = 'in';
    dom.width.value = (current.hint_width / 72).toFixed(2);
    dom.height.value = (current.hint_height / 72).toFixed(2);
  }
  syncExportFields();
  dom.dialog.showModal();
}

/** Show only the options the chosen format has, and say what it will produce. */
function syncExportFields() {
  const format = dom.format.value;
  const raster = ['png', 'jpeg', 'tiff', 'webp'].includes(format);
  const pixelUnit = dom.unit.value === 'px';

  dom.qualityField.hidden = format !== 'jpeg';
  dom.svgFields.hidden = format !== 'svg';
  // The compression choices belong to the format, so repopulate only when
  // it changes — this runs on every size-field keystroke, and a rebuild
  // would reset the choice each time. The default sits first.
  const choices = COMPRESSION[format];
  dom.compressionField.hidden = !choices;
  if (choices && dom.compression.dataset.format !== format) {
    dom.compression.dataset.format = format;
    dom.compression.textContent = '';
    for (const [value, label] of choices) {
      const option = document.createElement('option');
      option.value = value;
      option.textContent = label;
      dom.compression.appendChild(option);
    }
  }
  // A vector file has no resolution of its own, so dpi is only asked for when
  // it is what turns a pixel count into a size.
  dom.dpiField.hidden = !raster && !pixelUnit;

  // Export All writes one file per open document at this same size and
  // format, so the submit button says where it is going.
  dom.go.textContent = dom.all.checked ? 'Choose a folder…' : 'Export…';

  // An empty window reaches this dialog only through Export All, and has
  // nothing of its own to export once the box is cleared.
  dom.go.disabled = current === null && !dom.all.checked;
  if (dom.go.disabled) {
    dom.note.textContent = 'This window has no document — check “Every open document” to export the others.';
    return;
  }

  const dpi = Number(dom.dpi.value) || 96;
  const width = Number(dom.width.value);
  const height = Number(dom.height.value);
  const perInch = { in: 1, mm: 1 / 25.4, pt: 1 / 72, px: 1 / dpi }[dom.unit.value];

  if (!(width > 0 && height > 0 && perInch > 0)) {
    dom.note.textContent = 'Width and height must both be positive.';
    return;
  }

  const inchesWide = width * perInch;
  const inchesHigh = height * perInch;
  if (raster) {
    const px = Math.round(inchesWide * dpi);
    const py = Math.round(inchesHigh * dpi);
    dom.note.textContent =
      px > MAX_EXPORT_PX || py > MAX_EXPORT_PX
        ? `${px} × ${py} px is past the ${MAX_EXPORT_PX} px limit — reduce the size or the resolution.`
        : `${px} × ${py} pixels, ${inchesWide.toFixed(2)} × ${inchesHigh.toFixed(2)} in.`;
  } else {
    dom.note.textContent = `${(inchesWide * 72).toFixed(0)} × ${(inchesHigh * 72).toFixed(
      0,
    )} pt, ${inchesWide.toFixed(2)} × ${inchesHigh.toFixed(2)} in.`;
  }

  if (dom.all.checked) {
    dom.note.textContent +=
      ' One file per open document, named after its own file.';
  }
}

async function runExport() {
  if (current === null && !dom.all.checked) return;
  const spec = {
    format: dom.format.value,
    width: Number(dom.width.value),
    height: Number(dom.height.value),
    unit: dom.unit.value,
    dpi: Number(dom.dpi.value) || 96,
    jpeg_quality: Number(dom.quality.value) || 90,
    compression: dom.compressionField.hidden ? null : dom.compression.value,
    outline_text: dom.outlineText.checked,
    embed_fonts: dom.embedFonts.checked,
  };
  try {
    if (dom.all.checked) {
      const report = await invoke('export_all_documents', { spec });
      const failed =
        report.failed.length > 0
          ? `\n${report.failed.length} failed: ${report.failed
              .map((failure) => `${failure.name} — ${failure.error}`)
              .join(', ')}`
          : '';
      toast(`Wrote ${report.written.length} file(s) to ${report.dir}.${failed}`);
      return;
    }
    const report = await invoke('export_document', {
      spec,
      suggestedName: current.title,
    });
    const size = `${(report.bytes / 1024).toFixed(0)} kB`;
    const warnings =
      report.warnings.length > 0
        ? `\n${report.warnings.length} warning(s): ${report.warnings.join(', ')}`
        : '';
    toast(`Wrote ${report.path} — ${report.width} × ${report.height}, ${size}.${warnings}`);
  } catch (error) {
    // Closing the dialog is not a failure worth reporting.
    if (String(error).includes('canceled')) return;
    warn(String(error));
  }
}

/**
 * Install this document's theme on every other open document (⇧⌘T). The
 * other windows hear it over `theme-applied` and redraw themselves.
 */
async function applyThemeToAll() {
  if (current === null) return;
  try {
    const count = await invoke('apply_theme_to_all');
    toast(
      count === 0
        ? 'No other documents open.'
        : `Applied this theme to ${count} document${count === 1 ? '' : 's'}.`,
    );
  } catch (error) {
    warn(String(error));
  }
}

/**
 * Discard every edit since the document was last read (⇧⌘R), then redraw
 * and re-read the sidebar — the same follow-up a reload gets.
 */
async function revertToOriginal() {
  if (current === null) return;
  try {
    await invoke('revert_to_original');
    toast('Reverted to the saved document.');
  } catch (error) {
    warn(String(error));
    return;
  }
  view.refresh();
  themePanel.load({ fresh: true });
}

/** Copy the plot to the clipboard as PDF + SVG (+ PNG where a GPU allows). */
async function copyPlot() {
  if (current === null) return;
  try {
    // Rendered at the view's own size: what you see is what you get, and a
    // document reflows at a new size rather than scaling.
    const report = await invoke('copy_plot', { geometry: view.size });
    const warnings =
      report.warnings.length > 0
        ? `\n${report.warnings.length} warning(s): ${report.warnings.join(', ')}`
        : '';
    toast(`Copied as ${report.formats.join(', ')} — paste it where it is going.${warnings}`);
  } catch (error) {
    warn(String(error));
  }
}

// ─── Wiring ─────────────────────────────────────────────────────────────────

dom.openEmpty.addEventListener('click', openDialog);
dom.bannerClose.addEventListener('click', hideBanner);

dom.cancel.addEventListener('click', () => dom.dialog.close());
dom.form.addEventListener('submit', (event) => {
  event.preventDefault();
  // Return in a field submits implicitly; a disabled button means there is
  // nothing to export, so the dialog stays up saying why.
  if (dom.go.disabled) return;
  dom.dialog.close();
  runExport();
});
dom.resizeCancel.addEventListener('click', () => dom.resizeDialog.close());
dom.resizeForm.addEventListener('submit', (event) => {
  event.preventDefault();
  dom.resizeDialog.close();
  runResize();
});
for (const element of [dom.format, dom.unit, dom.width, dom.height, dom.dpi, dom.all]) {
  element.addEventListener('input', syncExportFields);
  element.addEventListener('change', syncExportFields);
}

/** Input types whose text the field edits — and so undoes — itself. */
const TEXT_INPUT_TYPES = new Set(['text', 'search', 'url', 'email', 'tel', 'password', 'number']);

/**
 * Whether `element` keeps an undo history of its own, which ⌘Z must reach
 * rather than the theme's.
 *
 * The label session's hidden input is the exception: Rust holds that text,
 * the input itself is always empty, and every keystroke in it is already a
 * step in the theme panel's history.
 */
function ownsUndo(element) {
  if (!element || element.id === 'label-input') return false;
  if (element.isContentEditable || element.closest?.('.cm-editor')) return true;
  if (element.disabled || element.readOnly) return false;
  if (element.tagName === 'TEXTAREA') return true;
  return element.tagName === 'INPUT' && TEXT_INPUT_TYPES.has(element.type);
}

/**
 * Undo (or redo) whatever has focus: a text field's own edit when one is
 * being typed in, the theme panel's otherwise.
 *
 * Reached from a menu item of ours — the general Undo where the platform has
 * no native one, or Undo Theme Edit where it does. Only the first can find a
 * field focused and hand the step to it; Undo Theme Edit names the tree, so
 * it acts on the tree whatever has focus.
 */
function undoOrHandOff(redo) {
  if (!APPLE && ownsUndo(document.activeElement)) {
    document.execCommand(redo ? 'redo' : 'undo');
    return;
  }
  if (redo) themePanel.redo();
  else themePanel.undo();
}

/** Menu items and their keyboard equivalents reach the same actions. */
function act(id) {
  switch (id) {
    case 'open':
      openDialog();
      break;
    case 'export':
      showExport();
      break;
    case 'export-all':
      showExport(true);
      break;
    case 'copy-plot':
      copyPlot();
      break;
    case 'resize-window':
      showResize();
      break;
    case 'toggle-dark':
      setDark(!dark);
      break;
    case 'apply-theme-all':
      applyThemeToAll();
      break;
    case 'revert-to-original':
      revertToOriginal();
      break;
    case 'save':
      saveTheme();
      break;
    case 'toggle-theme-panel':
      themePanel.toggleMode('theme');
      break;
    case 'toggle-label-panel':
      themePanel.toggleMode('labels');
      break;
    case 'undo':
      undoOrHandOff(false);
      break;
    case 'redo':
      undoOrHandOff(true);
      break;
    default:
      break;
  }
}

// Sent to the focused window only, so ⌘E exports the plot being looked at
// rather than every open one.
listen('menu-action', (event) => act(event.payload));

// Inversion is window-wide, so the window that was clicked is not the only one
// that has to redraw.
listen('theme-changed', (event) => {
  dark = Boolean(event.payload);
  view.refresh();
});

// This window was empty and has been given a document.
listen('document-bound', (event) => show(event.payload));

// Rust held a close on a dirty document and asks here, because the choice
// may be "save", which only this window's edit state can do honestly. Don't
// Save and a successful Save destroy the window outright — `close()` would
// only come back through this same question.
listen('confirm-close', () => {
  if (current === null || dom.closeDialog.open) return;
  dom.closeHeading.textContent = `Do you want to save the changes to "${current.title}"?`;
  // Empty until an answer names itself, so every other way the sheet goes
  // away — Cancel, Escape, ⌘. — reads as a cancel when it closes.
  dom.closeDialog.returnValue = '';
  dom.closeDialog.showModal();
});

dom.closeCancel.addEventListener('click', () => dom.closeDialog.close());

// However the sheet was dismissed without an answer, a held close that was a
// quit asking is stood down — or Rust would still be quitting, and the next
// Don't Save in any window would take the whole app with it. Don't Save and
// Save close with their own return value and leave the quit to
// `quit_if_clean`.
dom.closeDialog.addEventListener('close', () => {
  if (dom.closeDialog.returnValue !== '') return;
  invoke('cancel_quit').catch((error) => warn(String(error)));
});

// Don't Save and a successful Save report *before* going away — after
// destroy() this webview is dead and the invoke would never reach Rust. When
// the held close was a quit asking, the quit resumes once no other dirty
// document remains, and the exit itself tears the window down; otherwise the
// window destroys itself.
const resolveClose = async () => {
  if (!(await invoke('quit_if_clean'))) getCurrentWindow().destroy();
};

dom.closeDiscard.addEventListener('click', () => {
  dom.closeDialog.close('discard');
  resolveClose();
});

dom.closeForm.addEventListener('submit', (event) => {
  event.preventDefault();
  saveTheme().then((saved) => {
    // A failed save keeps the window; the banner says why. So does a sheet
    // dismissed while the save was writing: that was a cancel, already
    // reported as one.
    if (!saved || !dom.closeDialog.open) return;
    dom.closeDialog.close('save');
    resolveClose();
  });
});

// ⌘D is Don't Save, as in every macOS save sheet. Escape cancelling is the
// dialog element's own.
dom.closeDialog.addEventListener('keydown', (event) => {
  if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'd') {
    event.preventDefault();
    dom.closeDiscard.click();
  }
});

listen('document-reloaded', (event) => {
  if (current === null || event.payload.id !== current.id) return;
  current = event.payload;
  hideBanner();
  view.refresh();
  // The file on disk wins over any edits in flight — in every scope.
  themePanel.load({ fresh: true });
});

// Another window installed its theme on this document: redraw and re-read
// the sidebar, exactly as a reload does — the document changed out from
// under this window.
listen('theme-applied', (event) => {
  if (current === null || event.payload.id !== current.id) return;
  view.refresh();
  themePanel.load({ fresh: true });
});

listen('document-reload-failed', (event) => {
  const { id, message: text } = event.payload;
  if (current === null || id !== current.id) return;
  current = { ...current, stale: text };
  warn(`This document could not be reloaded.\n${text}`);
});

// Tauri's own drag-drop is enabled, which *suppresses* HTML5 drag and drop in
// the webview — so a `drop` listener would never fire and this is the only
// route. The filter is on the extension because a folder or a stray file
// dropped on a viewer should be ignored, not reported.
getCurrentWebview().onDragDropEvent((event) => {
  const { type, paths } = event.payload;
  if (type === 'enter' || type === 'over') {
    dom.drop.hidden = false;
    return;
  }
  dom.drop.hidden = true;
  if (type === 'drop') {
    openPaths((paths ?? []).filter((path) => path.toLowerCase().endsWith('.hep')));
  }
});

// The webview's own context menu — Reload, Inspect Element — is the single
// most obvious tell that a window is a browser. There is nothing selectable
// here for a menu to act on anyway.
window.addEventListener('contextmenu', (event) => event.preventDefault());

// ⌘. dismisses a sheet on macOS, which `<dialog>` does not do for itself.
window.addEventListener('keydown', (event) => {
  if (event.key !== '.' || !(event.metaKey || event.ctrlKey)) return;
  const sheet = [dom.dialog, dom.resizeDialog, dom.closeDialog].find((dialog) => dialog.open);
  if (sheet) {
    event.preventDefault();
    sheet.close();
  }
});

// The menu's accelerators are drawn on every platform but only *fire* on
// macOS, where the menu belongs to the application. Elsewhere the menu is the
// window's, and a keystroke goes to the webview — which never hands it back to
// the message loop the menu would be translated in, so Ctrl+O does nothing
// while File ▸ Open works. Binding the same keys here closes the gap through
// the same `act` the menu routes to. Only off macOS: there the native
// accelerator already fired, and a second handler would open two dialogs for
// one ⌘O.
if (!APPLE) {
  const SHORTCUTS = {
    o: 'open',
    e: 'export',
    s: 'save',
    j: 'toggle-theme-panel',
    l: 'toggle-label-panel',
  };

  window.addEventListener('keydown', (event) => {
    if (!event.ctrlKey || event.altKey || event.metaKey) return;
    const key = event.key.toLowerCase();

    // Undo and redo are bound below, on every platform.
    if (key === 'z' || key === 'y') return;
    if (event.shiftKey) {
      if (key === 'i') {
        event.preventDefault();
        act('toggle-dark');
      } else if (key === 'e') {
        event.preventDefault();
        act('export-all');
      } else if (key === 'c') {
        event.preventDefault();
        act('copy-plot');
      } else if (key === 'd') {
        event.preventDefault();
        act('resize-window');
      } else if (key === 't') {
        event.preventDefault();
        act('apply-theme-all');
      } else if (key === 'r') {
        event.preventDefault();
        act('revert-to-original');
      }
      return;
    }
    if (SHORTCUTS[key]) {
      event.preventDefault();
      act(SHORTCUTS[key]);
    } else if (key === 'w') {
      // Closing is the window's own, not a document action, so it does not go
      // through `act`. Rust closes the document when the window is destroyed.
      event.preventDefault();
      getCurrentWindow().close();
    }
  });
}

// Undo and redo, on every platform, and the one shortcut decided by focus
// rather than by key. The Edit menu's Undo and Redo are the platform's own
// wherever it has them: on macOS they are sent to the first responder, which
// is how a text field — or the YAML editor — undoes its own typing, and they
// are also what carries ⌘V and ⌘X to a field at all. Off macOS a keystroke
// reaches the page first anyway, and a native Undo on Windows arrives as one.
// So a keystroke in a field is left alone, for the field's own history; and
// anywhere else it is the theme panel's, claimed here so the native item —
// with nothing of the webview's to undo — never sees it. CodeMirror binds
// ⌘Z itself, and an event it has claimed is not looked at twice.
window.addEventListener('keydown', (event) => {
  if (event.defaultPrevented || event.altKey) return;
  const mod = APPLE ? event.metaKey && !event.ctrlKey : event.ctrlKey && !event.metaKey;
  if (!mod) return;
  const key = event.key.toLowerCase();
  // Ctrl+Y is Windows' redo, and harmless elsewhere off macOS.
  const redo = (key === 'z' && event.shiftKey) || (!APPLE && key === 'y' && !event.shiftKey);
  if (key !== 'z' && !redo) return;
  if (ownsUndo(event.target)) return;
  // A sheet is up: the edit history underneath it is not what is in front.
  if (document.querySelector('dialog[open]')) return;
  event.preventDefault();
  act(redo ? 'redo' : 'undo');
});

// ─── Boot ───────────────────────────────────────────────────────────────────

async function boot() {
  let attachment;
  try {
    // A window created for a document is bound to it before it exists, so
    // this is an answer rather than a race.
    attachment = await invoke('attach');
  } catch (error) {
    warn(String(error));
    show(null);
    return;
  }

  dark = attachment.dark;

  // The plot's theme starts where the desktop is, and stops following it the
  // moment somebody says otherwise: a document's own light or dark is a
  // property of the picture, not of the desktop. Only the *first* window
  // decides — a later one adopts what the app is already in, which is why the
  // request is skipped when it would change nothing.
  const desktopDark = window.matchMedia('(prefers-color-scheme: dark)').matches;
  if (desktopDark !== dark) {
    await setDark(desktopDark);
  }

  show(attachment.document ?? null);
}

boot();
