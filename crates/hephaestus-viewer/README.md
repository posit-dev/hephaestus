# hephaestus-viewer

A desktop viewer for hephaestus plot documents. Double-click a `.hep` and it
opens; drop one on the window and it becomes a tab; resize and the plot
**reflows** — axes re-lay-out, ticks recompute, text re-wraps — rather than
stretching.

A `.hep` carries a plot's *configuration*, not a picture of it, which is what
makes that possible: the viewer re-solves the layout at whatever size the
window has. It is a Tauri shell whose webview is chrome and canvas only, over a
native Rust core that reads documents and rasterizes them on the GPU through
`vello-hybrid`. There is no WebAssembly involved.

## What it does

- **Several documents at once**, one per window. On macOS the windows carry a
  shared tabbing identifier, so AppKit groups them into a **real** tab bar —
  drag to reorder, drag out to detach, ⌘⇧[ and ], Merge All Windows. On Windows
  and Linux, which have no OS-level window tabs, they are separate windows.
  Opening a file that is already open brings its window forward rather than
  duplicating it.
- **Opens from anywhere** — the File menu, drag and drop, a command-line
  argument, a double-click in Finder or Explorer, or a second launch, which
  forwards its argument to the running window.
- **Watches and reloads.** Re-run whatever writes the `.hep` and the tab
  updates. A file caught mid-write is retried; a file this build genuinely
  cannot read leaves the last good plot on screen and says why.
- **Exports** to PNG, JPEG, TIFF, WebP, SVG and PDF, at a size in inches,
  millimeters, points or pixels — the dialog opens at the view's own
  physical size at 300 dpi, so the default export matches what is on
  screen, at print resolution — and with the format's own settings: PNG
  and TIFF compression, JPEG quality, SVG text handling. Raster files
  declare their resolution, so they claim the physical size they were
  rendered for. SVG comes out editable —
  real `<text>` elements — and PDF comes out with its fonts embedded.
- **Inverts the theme**, following the desktop's light or dark setting until
  told otherwise.
- **Edits the theme and the labels.** The sidebar shares one panel between
  two tabs — View ▸ Theme Editor (⌘J) opens it on Theme, View ▸ Label
  Editor (⌘L) on Labels; the visible tab is the mode. The theme
  tree restyles every element live — colors, fonts, spacing, line work —
  and clicking part of the plot filters the tree to what was clicked.
  Label text is edited in the render itself: clicking a label places a
  blinking caret in the actual typeset text — painted into the frame by
  the renderer, not an overlay — with click/drag and double-/triple-click
  selection, and the Labels tab's format bar for bold, italic,
  underline, strikethrough, code, headings, lists and block quotes. The
  formatting edits the label's markdown source (flipping the theme
  element's `markdown` flag on first use), so every keystroke re-renders
  the real typography. The active scope's empty slots render as
  placeholder text — drawn by hephaestus itself, greyed, italic and
  underlined, and laid out like the real label — so a caption can be
  added where none exists. Edits are undoable (⌘Z / ⇧⌘Z), the window
  title carries a `*`
  while they're unsaved, File ▸ Save (⌘S) writes them back to the `.hep`,
  and closing a dirty window asks first — Save, Don't Save or Cancel.

## Building

```sh
cargo run                                  # opens an empty window
cargo run -- path/to/plot.hep              # …with a document
cargo test                                 # no GPU needed
cargo test --test render_smoke             # needs a working wgpu adapter
node tests/frontend/verify.mjs                         # the frontend, and its seam with Rust

HEPHAESTUS_VIEWER_TRACE=1 cargo run --release -- plot.hep   # what each frame costs
```

Note that a bare `cargo tauri build` recreates the `.app` from scratch and
thereby drops the embedded Quick Look extensions — use `./package-macos.sh`
for any build you intend to install, or previews and thumbnails silently stop
working.

The Tauri CLI is not needed for any of the above — the frontend is plain ES
modules with no build step. It *is* needed to produce an installable bundle,
which is also the only way to exercise the macOS double-click path:

```sh
cargo install tauri-cli --version '^2'
cargo tauri build
```

## Where things are

| | |
| --- | --- |
| `src/render/` | the thread that owns every document, the renderer, and the watcher |
| `src/windows.rs` | one window per document, and what makes them tab natively |
| `src/channel.rs` | the only seam between Tauri's threads and that one |
| `src/commands.rs` | what a window can ask for |
| `ui/` | the frontend: ES modules, no bundler — only what ships in the app |
| `tests/frontend/` | `verify.mjs` (the frontend and its seam with Rust) and the YAML smoke scripts |
| `vendor-build/` | the recipe that regenerates `ui/vendor/codemirror-yaml.js` |
| `docs/` | design notes, e.g. the label-editing CSS mockup |
| `AGENTS.md` | why it is shaped this way — start there before changing anything |

The short version of the shape: a `PlotComposition` is deliberately neither
`Send` nor `Sync`, so one thread owns all of them and everything else talks to
it over a channel — and one window shows one document, which is what earns the
native tab bar instead of a drawn one.
