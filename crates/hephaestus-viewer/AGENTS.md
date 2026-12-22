# crates/hephaestus-viewer/AGENTS.md

The desktop viewer: double-click a `.hep` and it opens, drop one on a window
and it opens beside it, resize and the plot **reflows** rather than scaling.
Plus the two things a viewer uniquely adds — export to every format the crate
writes, and watch-and-reload for iterating on a plot upstream.

Its own workspace, not a member of the crate above it, for the same reason the
two wasm clients are and arrived at from the opposite direction: cargo honors
`[profile]` only at a workspace root, and this one is an *application*. It
wants `opt-level = 3` / `lto = "thin"`, which is the last thing a wasm bundle
should inherit. See the note in `../../Cargo.toml`.

## Read this first: two facts the shape follows from

**One window shows one document**, for its whole life. See
[the window model](#one-window-per-document-which-is-what-buys-native-tabs)
below — it is the reason there is no tab strip in the HTML and no document id
on the command wire.

**One thread owns every document**, because a composition cannot leave it.

## One thread owns everything

**A `PlotComposition` is deliberately neither `Send` nor `Sync`** — its geoms
memoize shaped text behind `RefCell`/`Rc`. So it can go in no
`tauri::State<Mutex<…>>`, be guarded by no lock, and be moved to no other
thread once it exists.

Everything about this crate's shape follows from that:

- **One dedicated OS thread** (`render::spawn`) owns every open document, the
  single `HybridRenderer`, and the watcher. Nothing else touches a composition.
- **Tauri's managed state is five things, none of them a document**:
  `Render`, which is a `Mutex<mpsc::Sender<Request>>` and nothing more;
  `WindowMap`, which window shows which tab; `PendingOpens`, paths that
  arrived before `setup` (see below); `DirtyTabs`, the main thread's mirror of
  which documents have unsaved edits, for the close-confirm; and `Quitting`,
  whether a close is part of a quit. `channel.rs` ends with `const _: () =
  assert_send::<Request>();` — adding a request field that holds a composition
  or a scene fails there, at compile time, rather than at the line that sends
  it.
- **A panic costs one document, not the thread.** Every window shares it, so
  `Worker::dispatch` runs each request behind `catch_unwind`; a panic closes
  the document the request was about (unwatched, its `DirtyTabs` entry and
  window binding dropped), banners its window through `document-reload-failed`,
  and drops the renderer so the next frame builds a fresh one. The panicked
  `OpenDoc` is never touched again — it may be half-mutated, and it is
  `!UnwindSafe` by construction, which is why `AssertUnwindSafe` is sound only
  because of that. The caller of the panicking request sees `Dropped`.
- **Every command is `async`.** A plain `#[tauri::command]` runs on the main
  thread and all of these wait on the render thread, so a synchronous one would
  park the event loop for the length of a frame — the very thread a resize
  needs.

Two things fall out of it for free, and are worth not undoing: `hephaestus::text`'s
font collection is behind a global mutex and its layout context is
thread-local, so a single render thread contends with nobody and stays warm
across frames. Note that this is unaffected by there being many *windows* —
they all talk to the one thread, and share the one renderer.

## One window per document, which is what buys native tabs

The model is a document app's rather than a browser's. Opening a second
document opens a second window, and **on macOS every window carries the same
`tabbingIdentifier`, so AppKit groups them into a real tab bar** — drag to
reorder, drag out to detach, ⌘⇧[ and ], Show All Tabs, Merge All Windows. None
of that can be had from a tab strip drawn in a webview, and all of it is one
builder call (`windows::open_window`). The tab's label is the window's title,
which is why the title is set to the file name.

Consequences worth knowing before changing anything here:

- **No command takes a document id.** Rust reads it off the window the request
  came from (`WindowMap::tab_for`). A `tab` on the wire would be a second
  source of truth for something the window already is, and the two could
  disagree; `tests/frontend/verify.mjs` checks that none has crept back.
- **A window is bound to its document before it exists**, so a booting window
  *asks* what it is showing (`attach`) rather than being told.
  `WindowMap::reserve` takes the label and binds it in one locked step before
  `build()` runs, and `WindowMap::claim_vacant` fills an empty window the same
  way, so a webview fast enough to `attach` mid-build finds its document, and
  two concurrent opens can neither double-bind one window nor give one
  document two. So there is never a moment where a document has arrived and
  no window to tell — which is why buffering for a *window* is unnecessary.
  Buffering for the app itself is another matter: `RunEvent::Opened` can
  arrive before managed state exists, and that is what `PendingOpens` is for
  (see [below](#runeventopened-fires-before-setup)).
- **The first window is created synchronously in `setup`, unconditionally.**
  Reading a document is not instant, and the event loop exits the moment it
  finds itself with no windows — so opening the first one from the async task
  that reads the arguments is enough to make the app start and immediately
  stop. It opens empty and is then *filled*, which is the same path File ▸ Open
  from a blank window takes, so the reuse is not a special case.
- **Closing a window closes the document.** There is no other way to reach one,
  so keeping it would leak a composition and a directory watch.
- **⌘W is the platform's Close Window**, not an item of ours: letting AppKit do
  it is what makes it behave correctly for a tab inside a group.
- **Menu accelerators fire on macOS only.** The menu is the *application's*
  there, so AppKit translates ⌘E before anything else sees it. Elsewhere the
  menu belongs to the window and the keystroke goes to the webview, which never
  hands it back to the message loop that would translate it — so Ctrl+E does
  nothing while File ▸ Export works, which is what a Windows tester saw. The
  same keys are bound in `ui/app.js` off macOS, routed through the same `act`,
  and bound *only* off macOS since a second handler would open two dialogs for
  one ⌘O. Ctrl+N is the exception: a new window is Rust's to open and no
  command exposes it, so that one is still menu-only.
- **Menu items go to the focused window only.** A global emit would export
  every open plot on one ⌘E.

### Why the titlebar was left alone

The obvious native-feel move — an overlay titlebar with the toolbar's contents
beside the traffic lights — is **wrong once the tabs are native**, and would
have been a real bug. An overlay titlebar means `fullSizeContentView`, so the
webview's content extends *under* the titlebar region; the native tab bar lives
in that same region, so the toolbar would be hidden behind the tabs whenever a
window had more than one. The normal titlebar is also what gives the window a
real title and proxy icon, and the title is what labels the tab. So: standard
titlebar, native tab bar under it, our slim toolbar under that — which is
Finder's arrangement.

What the chrome does do for native feel is smaller and safer: `color-scheme:
light dark` so the platform draws its own scrollbars, controls and focus rings;
the `AccentColor` / `AccentColorText` system keywords so accents are the one
the user actually chose rather than a hardcoded orange; `-apple-system` with
`-webkit-font-smoothing: antialiased`, without which chrome text renders
visibly heavier than every other app on screen; the export modal as a sheet
dropping from the top edge with ⌘. to dismiss; `user-select: none`,
`overscroll-behavior: none`, and a suppressed context menu, since a webview's
Reload / Inspect Element menu is the single most obvious tell that a window is
a browser.

Vibrancy behind the toolbar is deliberately **not** done. It needs a
transparent window, which needs `macOSPrivateApi` and the `macos-private-api`
cargo feature, and the plot canvas is opaque and covers the window anyway — so
the cost is a private-API dependency for an effect visible in one 38 px strip.

## There is no wasm here

A Tauri app is a **native Rust binary** with a webview for chrome. This links
`hephaestus` by path, rasterizes through `vello-hybrid` on the real GPU, and
sends finished pixels over. Do not reach for `crates/hephaestus-wasm`: the two
share conventions, not code.

Because the webview owns presentation there is no surface to share and
`render_to_texture` is never called. `Renderer::render_to_buffer` normalizes to
**straight, un-premultiplied alpha on both backends** (see
`src/backend/mod.rs`), which is byte-for-byte what canvas `putImageData`
expects — so the premultiply divergence `src/window/AGENTS.md` reasons about
simply never arises here.

`vello-hybrid` rather than `vello`, for the reason the wasm client picked the
same rasterizer: no draw-count ceiling, so a 100k-mark scatter renders at all.

## The frame wire format

A frame crosses to the webview as **one opaque buffer**: a 32-byte header, then
either raw RGBA8 or a PNG. `src/render/frame.rs` writes it and `ui/frame.js`
reads it; `tests/frame_header.rs` and `tests/frontend/verify.mjs` are what keep the two in
step, since nothing else would fail if they drifted.

Two decisions in it are worth knowing:

- **The outcome rides in the header, not in a `Result`.** A frame overtaken by
  a newer one for the same tab comes back `FrameStatus::Superseded` with no
  payload, and the frontend drops it silently. During a resize drag that is the
  *common* case, so reporting it as a rejected promise would mean an exception
  per pointer move at every layer it passed through.
- **The header is 32 bytes because that is a multiple of four.** `ImageData`
  refuses a `Uint8ClampedArray` whose offset into the buffer is not, and the
  frontend takes a view rather than a copy precisely to avoid moving eight
  megabytes twice.

`Vec<u8>` from a command becomes `InvokeResponseBody::Raw` and is served as
`application/octet-stream`, reaching JS as an `ArrayBuffer` — verified in the
Tauri source, not assumed. It is *not* JSON-encoded as an array of numbers.
`asBytes` in `ui/frame.js` handles the array form anyway, because the
difference would otherwise show up only as catastrophic slowness.

### The encoding seam, and the Windows number that justifies it

`Encoding::{RawRgba, PngFast}` exists because Tauri's binary IPC is not
equally fast everywhere: upstream measures a few milliseconds per ten megabytes
on macOS and around **200 ms per ten megabytes on Windows** (tauri#11915). So
Windows defaults to `PngFast` — a plot is flat color and compresses hard, and
`createImageBitmap` decodes it *off* the main thread, which raw pixels cannot
do.

`HEPHAESTUS_VIEWER_TRACE=1` reports every frame's size and cost on stderr, and
`HEPHAESTUS_VIEWER_ENCODING=raw|png` forces either encoding, which is what
makes the two comparable on one machine. Measured here, release build, macOS
arm64, `examples/document.hep` in a 1200×800 window on a 2× display —
**2400×1464 device pixels**:

| | bytes per frame | steady-state frame |
| --- | --- | --- |
| `RawRgba` | 14.05 MB | 10.6 ms |
| `PngFast` | 282 kB | 17.0 ms |

Two things to read off that. **The compression ratio is ~50×**, far better than
the "well under 1 MB" the design assumed, because a plot really is mostly flat
fills — and 282 kB is small enough that Windows' IPC cost stops being the
bottleneck, where 14 MB raw would be roughly 280 ms of transport per frame.
And **a frame is bigger than a naive estimate suggests**: the design reasoned
about 8 MB, and a 2× display in a modest window is already 14 MB.

The first frame in a fresh process is 130–220 ms rather than 10, which is
adapter and device acquisition, not rendering; it is paid once.

#### What Windows actually reports

A first pass on a Windows machine (#46), same document, **2560×1311**:

| | bytes per frame | render + encode |
| --- | --- | --- |
| `RawRgba` | 13.42 MB | 251 ms |
| `PngFast` | 209 kB | 1410 ms |

**The compression ratio holds — 64×, even better than macOS's 50×** — so the
premise the seam was built on is confirmed on both platforms: a plot is flat
color and PNG is the right shape of answer.

**The timings settle nothing yet, and the reason is worth knowing.** Two
things stand between them and a decision. They are *debug* builds, where the
`png` crate's deflate runs unoptimized and is the one term that inflates by an
order of magnitude — which is exactly the term `PngFast` adds. And the trace
measures **render plus encode, not transfer**, so the raw column is missing the
IPC cost that is the whole reason `PngFast` exists: at upstream's rate 13.42 MB
is another ~270 ms that never appears in the number, while 209 kB is ~4 ms.
Read with both corrections the two are close enough that either could win.

One thing the trace does show plainly: steady-state raw frames cost 110–140 ms
almost regardless of size, from 0.33 MB to 2.6 MB, so on that machine
**rendering dominates** and an encoder's cost is added to a larger base than it
is here.

So the default stays `PngFast` on Windows, and the measurement is still open —
but it is now *obtainable*, which it was not: a release build sets
`windows_subsystem = "windows"` and therefore had no stdout for the trace to go
to, which is why the numbers above are from debug builds. `reattach_console`
in `src/lib.rs` fixes that, so the same two commands in release now answer the
question properly.

**Linux is still unmeasured.**

### Draft frames

`FrameSpec::draft` renders at half the size *and* half the dpi. Halving both
leaves the point-space extent — `px / dpi × 72`, the only thing the layout is
solved against — unchanged to within half a pixel, so a draft is the same
picture at a quarter of the pixels rather than a different one. That claim is
load-bearing for the whole resize feel, so
`tests/render_smoke.rs::a_draft_frame_solves_the_same_layout` measures where
the ink actually lands in both and holds them to 2%.

The frontend asks for a draft while the size is moving and a crisp frame 150 ms
after it settles. The *first* frame of a document is never a draft: there is no
previous picture to stretch, so a draft would only be briefly blurry.

## The resize loop is the wasm client's, inverted

Sizes are **device pixels** and dpi is **`96 × devicePixelRatio`**, which is
the pair that makes a theme length in points come out the right physical size —
same as `crates/hephaestus-wasm/js/hephaestus.js`. The `ResizeObserver` asks
for `device-pixel-content-box` and falls back to the CSS box times the ratio,
and a re-armed `matchMedia('(resolution: …dppx)')` catches a move between
monitors of different densities, which changes the ratio without necessarily
changing the CSS box.

What is **not** shared is when the drawing happens, and the difference is the
one thing to understand before touching `ui/view.js`:

| | wasm client | here |
| --- | --- | --- |
| pixels available | synchronously, in the observer callback | asynchronously, from another thread |
| so | assign `canvas.width`, draw, same paint | canvas is sized in **CSS only** |
| backing store assigned | in the callback | in the same synchronous block as `putImageData`, when pixels arrive |
| during a drag | every frame is crisp | the previous frame stretches until the new one lands |

Assigning `canvas.width` **clears the drawing buffer**. The wasm client gets
away with doing it early because it draws before the browser next paints; here
it cannot, so the buffer is left alone until there are pixels for it. The
canvas is therefore never cleared and never sized to something it has no
picture for. `frame.js::resizeTo` is the whole of it, and the PNG path decodes
*before* resizing for the same reason.

One outstanding frame per view, latest wins — and a pending crisp request is
never downgraded to a draft by a later one, or letting go of the mouse could
leave a blurry picture on screen. The render thread coalesces on its own side
too (`Worker::dispatch`), so a queue that built up while a frame was drawing
costs one render rather than ten.

## Opening a file: four paths, and only three are testable unbundled

- **Dialog** — `tauri-plugin-dialog`, **from Rust**. A Rust-side dialog needs no
  entry in `capabilities/default.json`, and the frontend has no bundler, so the
  alternative was hand-rolling `invoke('plugin:dialog|…')` against a permission
  list. The callback form is used rather than `blocking_*`, so nothing blocks
  an async task.
- **Drag-drop** — Tauri's `dragDropEnabled` is on, and it **suppresses HTML5
  drag and drop in the webview**. A `drop` listener would never fire;
  `getCurrentWebview().onDragDropEvent()` is the only route.
- **argv** — Windows and Linux associations pass the path as an argument. Note
  the filter on arguments starting with `-`: macOS passes `-psn_…` to a bundled
  app.
- **macOS double-click** — Launch Services sends an Apple Event, not an
  argument. Tauri surfaces it as `RunEvent::Opened { urls }`. **Only reachable
  in a bundled build** (`cargo tauri build`), never from `cargo run`, and see
  below for the ordering trap that makes it the hardest of the four.

### `RunEvent::Opened` fires before `setup`

Not "can fire before the webview loads" — **before the setup hook itself**.
Measured on a first launch by double-click, with a timestamped log:

```
141.864  RunEvent::Opened ["/private/tmp/dbl.hep"]
141.874  setup: argv paths = []          ← 10 ms later
```

Which matters because `Render` is managed *in* `setup`. Reaching for it on the
open path with `Manager::state` — the panicking accessor — panics inside the
spawned task that would have opened the document, and **a panic in a spawned
task is swallowed**. The symptom is an app that comes up empty on the first
double-click and works on the second, with nothing logged anywhere.

So `deliver` uses `try_state` and, when the render thread is not up yet, holds
the paths in `PendingOpens` (`windows.rs`); the end of `setup` drains them
after starting the thread and opening the first window. Arguments are
delivered by the same call, so there is one path rather than two.

The arm carries `#[cfg(target_os = "macos")]` because the variant exists on
macOS and iOS alone — without it no other platform compiles at all, which is
how this crate reached a Windows tester as a build error. `cargo check
--target x86_64-pc-windows-msvc` in CI is the guard.

### Observing a launch that Launch Services started

The double-click path can only be exercised by letting Launch Services start
the process, which means no control over the environment — so for a while the
only way to see anything was temporary instrumentation writing to a file.
`open` can do better, and this is the way to check it:

```sh
open --env HEPHAESTUS_VIEWER_TRACE=1 --stderr /tmp/launch.log \
     -a "…/HEP Editor.app" some.hep
cat /tmp/launch.log        # a frame line means the document loaded
```

**Run the no-file control alongside it**, or the check proves nothing: launched
with no argument the app must render *nothing* (an empty window asks for no
frames), so a frame in the first case is evidence the document arrived rather
than evidence the app started.

Note that `open` on a file whose handler is already running is the *second*
double-click, which always worked — `pkill -f "HEP Editor.app"` between
runs or the interesting case is skipped entirely.

`tests/frontend/verify.mjs` checks that `deliver` still uses `try_state`, still buffers,
and that something still drains — each of which alone would silently
reintroduce the bug.

A note on why the *previous* attempt at this was wrong. An earlier shape
buffered until the frontend collected, on the theory that the risk was a window
not yet listening. That was deleted when the window-per-document model made a
binding exist before its window did — which is true, and does close that race.
The race it does not close is this one: managed state not existing yet. Two
different problems with similar-looking symptoms.

`tauri-plugin-single-instance` is registered **first**, as it requires, and
forwards a second launch's argv to the running process. Needed on Windows and
Linux; macOS already single-instances a bundled app.

A path is canonicalized on open, and that canonical form is the document's
identity: it is what recognizes a re-open through a different spelling (so
double-clicking the same file twice focuses its tab rather than opening a
second copy) and what the watcher's event paths can be compared against.

### The one hand-written piece of the association story

`bundle.fileAssociations` gets macOS `CFBundleDocumentTypes` and the Windows
`Software\Classes` keys for free, and writes the Linux `.desktop` entry's
`MimeType=`. What nothing generates is a declaration of what
`application/x-hephaestus-plot` *is* — so `packaging/hephaestus-viewer.xml` is
a shared-mime-info file with a `<magic>` rule on the container's ASCII
`HEPHPLOT` at offset 0, installed by the deb and rpm `files` maps. Without it
the desktop has a handler for a type it cannot recognize. **The exact packaging
hook is unverified** — nobody has run `cargo tauri build` on Linux here.

The same `files` maps install the thumbnailer: the `.thumbnailer` data file and
`/usr/bin/hephaestus-thumbnailer`, which the bundler copies from
`../hephaestus-thumbnailer/target/release/`. **That binary must be built before
`cargo tauri build`**, or the bundle fails on a missing source path.
`./package-linux.sh` does exactly that (`cargo build --release` in the sibling
crate, then the bundler); a bare `cargo tauri build` on Linux does not.
`tauri.conf.json` is plain JSON and cannot carry the note itself.

## Watching, and why the watch is on the directory

**The watch goes on the parent directory, non-recursively — never on the
file.** A careful writer saves atomically: write a temporary file, rename it
over the target. That replaces the inode, so a watch registered against the
file follows the old one, survives exactly one save, and then goes permanently
deaf *without reporting anything*. One directory is watched once however many
documents in it are open, hence the reference counting in `watch.rs`.

An event path is not guaranteed to be spelled the way the document was
registered — on macOS an FSEvents path arrives resolved through `/private`, so
`/tmp/a.hep` is reported at `/private/tmp/a.hep`. `Registry::tab_for` tries the
literal path and then the canonical one.

A removal is deliberately **not** worth reloading. A document whose file has
gone is still a plot on screen that can be exported, so the viewer keeps
showing it rather than reporting a failure nobody asked about — and a rename
over the file, which is how an atomic save arrives, is reported as a
modification of the destination rather than a removal. `watch::changed_paths`
drops removals and the source end of a rename; a rename FSEvents reports
without saying which end (`RenameMode::Any`) still triggers a reload, and the
read that then finds no file is treated as nothing to do — no retry, no
banner. A file that comes back is a creation, and reloads.

### What a reload may not undo

Two rules sit between a change event and `OpenDoc::reload`, both in
`render::reload_gate`:

- **Bytes the document already holds are not a change.** A save writes into
  the watched directory, so every save comes back ~250 ms later as an event
  on its own file; `doc.bytes` is updated by the save to exactly what it
  wrote, so the re-read compares equal and nothing happens. Without this,
  every save reloaded the document it had just written — dropping the
  picker provenance (`base_origin`, `pristine_base`) and anything edited in
  the meantime.
- **A dirty document is never reloaded over.** An external change to a file
  with unsaved edits keeps the edited composition on screen, sets `stale`,
  and banners the window through `document-reload-failed`, saying the edits
  were kept. Saving overwrites the file and clears the banner; closing
  without saving and reopening shows the new version.

A reload — and Revert to Original, which is a reload of the held bytes —
also ends any open in-render label session, silently, since its working text
and its cancel-restore text both describe the document being replaced.

The save itself goes through `doc::write_replacing`: a `create_new` sibling
under a randomized hidden name (so a planted symlink or a stranger's file of
that name is refused, not followed or truncated), the original file's
permissions copied over, `sync_all` before the rename, and the temporary
removed on any failure.

### Retryable versus fatal

A watcher can fire while a writer is halfway through, and a truncated prefix
fails to decode in whatever way the cut happened to land. `error::retryable`
splits the two cases because both are common and the right answer is opposite:

- **Fatal** — `UnsupportedVersion` (the reader's check is **equality** on
  `FORMAT_VERSION_MAJOR`, not a floor, so one end or the other needs a
  different build), `UnsupportedFlags`, `UnknownCriticalChunk`, `UnknownGeom`.
  Statements about the document; waiting will not help.
- **Everything else** — retried at 150 / 400 / 900 ms. Written as a wildcard
  match so a new `DocumentError` variant defaults to retryable, which is the
  safe direction: a spurious retry costs 150 ms, a spurious banner costs
  trust.

`tests/reload_classify.rs` checks the classification *and* checks that a real
truncated document lands on the retry side — every seventh prefix of the
fixture, since where the cut falls decides which error comes out.

**A failed reload keeps the last good composition on screen.** The file on disk
is broken; the plot the user is looking at is not, and it is still exportable.
The tab is marked and a banner explains.

## Export

Every format starts from a composition **read back from the document's own
bytes** (`OpenDoc::fresh_composition`), never from the one on screen. Drawing
leaves a solved layout cached against the size it was drawn at, and an export
is almost never that size. `examples/document_load.rs` in the parent crate does
the same thing for the same reason.

- **Raster** — device pixels at the requested dpi, one `render_to_buffer`, then
  the writer in `src/image/`. The dpi is passed through to every writer: a file
  that declares nothing is read as 72 dpi, so a 300 dpi export would claim four
  times its physical size. `tests/render_smoke.rs` reads the `pHYs` chunk back
  to check it.
- **SVG and PDF** — both are handed **`dpi = 72` and a size in points**. Then a
  length in the theme, a coordinate in the file and the page's own size are all
  one unit: for PDF the size *is* the MediaBox, and for SVG `SvgUnits::Pt`
  writes a physical size whose numbers match the `viewBox` rather than needing
  conversion into it. Handing SVG 96 dpi and asking for `Pt` would emit a
  width in points carrying a pixel count, which is wrong by 1.333.
- **The size check comes before the renderer check.** A 120000 px request is
  refused as a size problem, not as a missing adapter — the second message is
  true and names the wrong cause. `tests/export_vector.rs` pins the ordering,
  which is where the bug was found.
- **A machine with no adapter can still export SVG and PDF.** The renderer is
  built lazily and its failure remembered, so it is asked for once rather than
  once per frame, and `export()` takes `Option<&mut HybridRenderer>`.

`scene.warnings()` from both vector backends reaches `ExportReport::warnings`.
That is the crate's degradation channel — a flattened sweep gradient, a font
that could not be embedded — and dropping it would make those silent.

**Export All… (⌘⇧E) is the one app-scoped export.** Its dialog is the single
export's with "Every open document" pre-checked, but it asks for a *folder*
and the render thread walks every open document, writing each at the same
size and format, named after its own file with the format's extension — a
shared stem gets a `-2` suffix rather than an overwrite, and one document
failing lands in `ExportAllReport::failed` without stopping the rest. Hence
also the request carrying no tab, the single exception to the window-is-the-
document rule. The folder picker (`pick_folder.rs`) is hand-rolled on macOS
— an `NSOpenPanel` with its button relabeled "Export" — because the dialog
plugin exposes no prompt setter and an "Open" button reads wrong in a save
flow; elsewhere the plugin's picker stands.

## Clipboard copy

Edit ▸ Copy Plot (⌘⇧C) puts the open document on the system clipboard as
**parallel flavors**, so a paste into Keynote, PowerPoint or Illustrator
lands as vectors. The flavors carry the plot **at the size the window is
showing it** — what you see is what you get. The pasteboard negotiates
types, never sizes, and a document *reflows* at a new size rather than
scaling, so sizing the payloads to the document's natural size would paste
a different layout from the one copied. The vector flavors hold the view's
size in points; the PNG is rendered at 144 dpi over the same point size —
twice the pixels at an identical layout — which is generous enough that a
destination downscales, and downscaling is visually lossless.

The mechanics otherwise follow export's rules:
`render::export::clipboard_payloads` starts from `fresh_composition` (dark
mode included, via `theme_for`), hands the vector backends points at
72 dpi, and treats the PNG as best-effort — `copy_payloads` ignores a
`start_renderer` failure rather than failing the copy, because the
destinations that matter most take the PDF and need no GPU. With no view
geometry the sizing falls back to export's rule: the writer's recorded
hint, then `natural_size(72)`.

Two things are deliberately somewhere other than the obvious place:

- **The pasteboard write is the command's, not the render thread's**
  (`clipboard.rs`, called from `commands::copy_plot`). A native clipboard
  call can block on a system round-trip, and the render thread owns
  documents, not system services. What crosses the channel is payload bytes,
  which is all `CopyPayloads`'s reply carries.
- **Tauri's clipboard plugin is not used.** It writes a single flavor, and
  a copy worth pasting into both Keynote and PowerPoint is several — so the
  writes are hand-rolled: `NSPasteboard` UTIs on macOS (`com.adobe.pdf`
  first — flavor order is preference order — then `public.svg-image`,
  `public.png`), registered formats on Windows (`image/svg+xml`, `PNG` —
  the names Office itself writes; Windows has no standard PDF flavor, so
  the PDF goes unoffered there). Linux declines: GTK's clipboard needs a
  main-context ownership Tauri does not expose, and a fake was worse than a
  refusal.

The flavors are offered **eagerly**, not lazily (promised flavors /
`WM_RENDERFORMAT`): the payloads are small and already rendered by the time
the clipboard is touched, and a lazy provider has to outlive the copy, which
is real machinery for no saving. That is the follow-up if profiling ever
says otherwise.

`tests/clipboard_payloads.rs` pins the well-formedness and natural sizing of
the vector flavors; actual pasting is manual, and the Windows half — where
the registered SVG format name wants confirming against a real Office
install — belongs on the same machine pass as
`../hephaestus-explorer/TESTING-WINDOWS.md`.

**View ▸ Set Window Size… (⇧⌘D) is the determinism knob.** The payloads are
rendered at the view's size, so dialing the canvas to an exact size — 7 × 5
inches, say — makes a copy or a drag reproducible. The command takes a
*delta* (`resize_window_by`), because the dialog's unit is the canvas and
only the frontend knows how much of the window is not canvas: titlebar,
toolbar, an open sidebar. The dialog offers no px unit on purpose — a CSS
pixel is the canvas's own unit and a device pixel is the monitor's. A size
the screen cannot hold is **refused, with the largest fitting size named**:
macOS would otherwise silently clamp the window smaller, leaving the canvas
— and the next copy — a different size from the one asked for; Windows does
not clamp at all, so the check is also the only consistent behavior.

## Drag-out

Alt+drag on the canvas (Shift for the raster flavor) drags the plot out as
a **file** — into a slide deck, a Finder folder, anything that takes a file
drop. Where the clipboard offers parallel flavors and lets the destination
pick, a dragged file list is *N items*, so the drag carries exactly one:
PDF on macOS, SVG elsewhere, PNG when Shift is held. The payloads are the
clipboard copy's (`Request::CopyPayloads` again); `drag.rs` adds only the
two things a drag needs beyond them — materializing the payload at a real
path (the OS is handed a path, not bytes) and starting the native drag.

Three decisions to know before touching it:

- **The crate is `drag = "=2.1.1"`, pinned exact.** 2.2.0 moved to gtk
  0.19, and two crates linking `gtk-3` is a hard resolution conflict
  against this Tauri's 0.18. Unpin when Tauri's gtk moves.
- **`begin` runs on the main thread** (`run_on_main_thread` in
  `commands::drag_plot`): the crate's macOS half assumes one with
  `new_unchecked`, and its Windows half is modal anyway. The frontend
  invokes the command on `mousedown` and the render happens first — the
  tens of milliseconds before the OS takes the gesture over are invisible
  while the button is held.
- **Each drag gets its own scratch directory, reclaimed by age.** A drop
  callback does not fire on every platform, and emptying one shared
  directory before refilling it would delete the file of a drag still in
  flight from another window — so `materialize` numbers a fresh directory
  per drag under the per-process root and removes only directories older
  than an hour.
- **Linux declines, early.** `commands::drag_plot` refuses through
  `drag::check_supported` before anything is rendered or materialized, so
  the refusal reaches the frontend as an error toast rather than a log
  line — the same call GTK's clipboard forces on the copy path.
- **The cursor is the PNG payload.** The payloads are rendered at the
  view's geometry (see the clipboard section), so the PNG flavor already
  *is* the plot as the window is showing it — right aspect, right layout,
  dark mode included — and `drag_plot` hands it straight to `drag::begin`.

The gesture is modifier-based because there is deliberately no toolbar to
hang a drag handle on; the canvas's `title` attribute is the discoverability
story. `tests/drag_files.rs` covers the materialization; the gesture itself
is manual, on the same machine pass as the clipboard paste checks.

## Building and checking

The **Tauri CLI is not needed for `cargo build`**: the frontend is plain ES
modules with no bundler, so `frontendDist` is a directory that already exists
and there is no `beforeBuildCommand`. It *is* needed to produce a bundle, and
that is the only way to test the macOS double-click path.

```sh
cargo fmt && cargo clippy --all-targets -- -D warnings
cargo test                      # header, reload classifier, SVG/PDF export — no GPU
cargo test --test render_smoke   # frames and raster export — needs a wgpu adapter
node tests/frontend/verify.mjs    # the frontend, and its seam with Rust
cargo run -- ../../examples/document.hep   # unbundled, argv path
cargo tauri build                # then test double-click and drag-drop on the bundle

# What each frame costs, and which encoding carried it.
HEPHAESTUS_VIEWER_TRACE=1 cargo run --release -- ../../examples/document.hep
HEPHAESTUS_VIEWER_TRACE=1 HEPHAESTUS_VIEWER_ENCODING=png cargo run --release -- …
```

A `cargo build` of any profile is a Tauri **dev** build (`cargo:rustc-cfg=dev`
from the build script), which is enough to run the app and exercise every open
path but argv is the only one reachable without a bundle. An edit under `ui/`
does trigger a rebuild and does reach the binary — checked, since the frontend
is embedded rather than read from disk.

`Cargo.lock` **is committed** here, unlike in the two wasm siblings: this is an
application, and a reproducible build of one is worth having.

**The Windows bundle config is passed to the bundler, not named after the
platform.** Tauri merges a `tauri.<platform>.conf.json` into *every* build for
that platform, and `tauri-build` treats a declared `bundle.resources` path that
does not exist yet as a hard error — so with the Windows overlay named that
way, `cargo build` for Windows failed until `hephaestus-explorer`'s DLL had
been built, which is a build-order dependency between two crates that are
otherwise independent. A glob does not help; a missing match is the same error.
So the DLL mapping and the NSIS hook live in
`packaging/bundle-windows.conf.json`, which `package-windows.ps1` passes with
`--config`. Packaging gets the resource, an ordinary build does not need it,
and CI can check the crate for Windows at all.

**The Windows installer is per-machine.** The bundle config sets
`bundle.windows.nsis.installMode` to `perMachine`, because the shell extension
writes HKLM (the class keys and the preview-handler list) and Explorer loads
the DLL system-wide; a per-user install could not write them. The NSIS hook
runs `$WINDIR\Sysnative\regsvr32.exe`, since the installer is a 32-bit process
and a plain `regsvr32` would register in the 32-bit registry view. A failed
registration shows a message box and aborts the install; uninstall also deletes
the preview-handler list value, which `DllUnregisterServer` leaves behind.
`package-windows.ps1` checks `$LASTEXITCODE` after each native command, accepts
only `x86_64-pc-windows-msvc` as `-Target`, and passes it on to
`cargo tauri build`.

**A second launch is silent, which is confusing while developing.**
`tauri-plugin-single-instance` is doing its job: it forwards the new process's
arguments to the running one and exits `0` with no output. So a stray instance
left over from an earlier run makes every subsequent `cargo run` look like an
app that starts and immediately dies for no reason, with nothing on stderr to
say why. `pgrep -f hephaestus-viewer` first; it cost an hour once.

### Packaging, signing, and the Quick Look extension

`cargo tauri build` produces the app; it does **not** produce the app that
Finder previews a `.hep` with, because Tauri's bundler has no concept of an app
extension. `./package-macos.sh` drives the bundler and then does the three
things it cannot — build the two appexes (a space-bar preview and a Finder
thumbnail, separate bundles because an extension declares one extension
point), put them in `Contents/PlugIns/`, and re-sign:

```sh
./package-macos.sh                                    # ad-hoc, this machine
./package-macos.sh "Apple Development: …"             # a real identity
./package-macos.sh "Developer ID Application: …"      # for distribution
```

Three things about it are load-bearing:

- **Signing is inside-out.** A bundle's signature covers its nested code, so
  the appex is sealed before the app is signed over it. `--deep` is not the
  answer and is deprecated — it would re-sign the appex with the *app's*
  entitlements, dropping the App Sandbox a Quick Look extension must have.
- **The app is deliberately not sandboxed** (see `macos/entitlements.plist`).
  It opens documents from anywhere, watches their parent directories, and
  writes exports wherever a save dialog says; the directory watching in
  particular has no clean sandboxed answer. The extension inside it *is*
  sandboxed, which is mandatory there and unrelated.
- **`disable-library-validation` is not optional.** wgpu loads Metal and the
  system's driver bundles, which this app did not sign. Without the exception
  the hardened runtime refuses them and no adapter is found — surfacing as
  "cannot rasterize", not as a signing error.

The UTI is what ties the two together, and Tauri does emit it:
`bundle.fileAssociations[].exportedType` becomes `UTExportedTypeDeclarations`,
so `dev.posit.hephaestus.plot` is *declared* rather than merely claimed. The
extensions' `QLSupportedContentTypes` name the same string. Check the system
agrees with `mdls -name kMDItemContentType some.hep`.

**It conforms to `public.data`** (`tauri.conf.json`), so Finder files a
`.hep` with generic documents. Conforming to `public.image` instead — itself
`['public.data', 'public.content']`, so a superset rather than a swap — would
group it with pictures, and has precedent in `public.svg-image`, a vector
description of one picture that is markup rather than samples. The cost is
any third-party app declaring `public.image` broadly: it would offer to open a
`.hep` and fail. Preview and Photos enumerate specific content types rather
than declaring `public.image` wholesale, so neither would; Quick Look routes
by the exact UTI either way, so the extensions are unaffected by the choice.

**Timestamps follow the identity.** Both `package-macos.sh` and
`../hephaestus-quicklook/build-appex.sh` pass `--timestamp=none` only for the
ad-hoc identity `-`, which cannot reach a timestamp server. A real identity is
signed with codesign's default secure timestamp, which notarization requires.

**Distribution is not done.** Only a Developer ID Application certificate can
sign for it, notarization is a separate step
(`xcrun notarytool submit` then `xcrun stapler staple`), and neither is
scripted. Local use works with an Apple Development identity.

See `../hephaestus-quicklook/AGENTS.md` for the extensions themselves —
including the two `Info.plist` keys that are required and undocumented, the
coordinate-space trap in a thumbnail reply, and why `qlmanage` verifies
neither on macOS 26.

### `tests/frontend/verify.mjs` is not optional

Node has no DOM, so nothing can exercise a canvas here — which is precisely why
the checks are shaped the way they are. The failures worth catching are the
*silent* ones, and none of them is a compile error on either side:

- a `getElementById` / `querySelector('#…')` whose id was renamed in the HTML — returns `null`, then a
  `TypeError` at boot and a window that does nothing;
- an `invoke` naming a command Rust no longer registers, or a command nothing
  calls (dead surface a `pub fn` in a lib target draws no warning for);
- an `invoke` whose camelCase argument keys no longer match the command's
  snake_case Rust parameters (Tauri drops the unknown key, or fails the call on a
  missing required one), or a window method (`close`, `destroy`, …) whose
  `core:window:allow-*` permission is absent from `capabilities/default.json`;
- a `listen` on an event Rust never emits, or an emitted event nobody hears;
- a command that has grown a document id back, when the window is the document;
- the window capability's label pattern drifting from the labels
  `windows::open_window` actually generates — which would deny every command
  and leave a window that silently does nothing;
- the macOS tabbing identifier going missing, which turns every document into a
  detached window with no tab bar;
- the export dialog offering a format `ExportFormat` has no variant for;
- the dialog's pixel ceiling drifting from the crate's own
  `MAX_TEXTURE_DIMENSION`.

The script, and the two smoke scripts beside it, live in `tests/frontend/`
rather than `ui/` because `frontendDist` embeds everything under `ui/` in the
app binary; the same goes for `docs/label-editing-mockup.html`. Its checks
against `agalma` read the registry copy `Cargo.lock` pins, so no sibling
checkout is needed (they are skipped when the cargo cache lacks it).

Same bargain as `crates/hephaestus-wasm/verify-dist.mjs`: a crude static check
against finding out from a user. It was verified to *fail* on each of those,
which is the only thing that makes a passing run mean anything.

### The icons

`icons/icon.svg` is the master. To regenerate after changing it:

```sh
rsvg-convert -w 1024 -h 1024 icons/icon.svg -o icons/icon-source.png
rsvg-convert -w 16 -h 16 icon.svg -o icons/16x16.png
cargo tauri icon icons/icon-source.png
```

`cargo tauri icon` regenerates the PNG set, `.icns` and `.ico` from the
1024 px master — both container formats embed PNGs, which they have allowed
for many years — and also emits `android/` and `ios/` trees, which this
desktop-only app does not use; delete them. The 16 px PNG is rendered from the
SVG directly rather than downscaled, since the command stops at 32 px.
`generate_context!` **opens the first PNG in `bundle.icon` at compile time**,
so a missing icon is a build failure rather than a bundling one.

## Not built yet

- **A theme file format** (a crate-level want, broader than the viewer):
  something that can be parsed, applied, and extracted back out of a plot. It
  is the missing half of the theme editor below — an editor with nowhere to
  save to is a toy — and it belongs in the parent crate beside `document/`
  rather than here.
- ~~Theme editor with click-to-edit~~ **Built.** The sidebar
  (`ui/theme.js`, View ▸ Toggle Theme Panel) shows the theme as a tree with
  inheritance chains, fuzzy filter, and per-field editors; edits go back as
  whole-theme JSON over `set_theme` (the core crate's `serde` feature) and
  re-render live, and File ▸ Save writes them into the `.hep` with
  `write_composition` (`doc::write_replacing`, above). Click-to-edit runs on a second
  CPU-only `PickIndexScene<RecordingScene>` recorded during `Worker::draw` —
  not `with_picking` on the GPU scene, so the pick index is a per-document
  store rather than state in a shared renderer — and a hit becomes a theme
  path through `plot::pick::theme_path`. One cost to know: every frame pays
  a vector replay for the index. If that shows up in profiles, recording
  could become conditional on the sidebar being open.
- ~~A theme registry~~ **Built.** The bar above the theme tree picks a base
  from the six built-ins and the theme-kind entries of whatever
  `ThemeSearchPath::from_environment()` scans (`AGALMA_THEME_PATH` +
  `~/.config/agalma/themes`, re-scanned as the picker opens); a row below
  it layers part-kind entries over the base, added and removed
  individually (`OpenDoc.theme_parts`, merged in order). The kind split
  is agalma's `ThemeRegistry::kind` — the loader's own kind rule applied
  to the scanned source without loading it, since it has to run on a
  tokio worker. The bar also imports a theme YAML file or a `_brand.yml`
  (synthesized over `Theme::default`, so its export diff says
  `extends: default`) and exports the effective theme as standalone
  YAML, a sparse diff with `extends`, or the same diff as a part
  (`agalma`'s `export_theme_part_diff`). In a patch scope the base
  picker goes inert ("Inherit from composition") and the parts UI
  layers onto the patch instead: `OpenDoc.patch_parts` holds the named
  stack, its fold (`ThemePart::merged_over`) becomes the plots' single
  override, and a sidebar override edit retires the stack exactly as a
  base edit retires the document's layers. Replacing the base keeps the
  theme it replaced aside (`OpenDoc.doc_theme`, captured on the first
  replacement so sidebar edits made before it belong to what comes
  back), and the picker leads with a "Document theme" row that
  restores it. Either swap replays the adjustments layer onto the new
  base — the effective theme's diff against its anchor, round-tripped
  through `export_theme_part_diff` / `load_theme_part` and merged over
  the replacement — so picking a base never discards an edit. Two
  pieces of state make the
  diff modes possible: `OpenDoc.base_origin` (provenance — builtin /
  registry / brand / file) and `pristine_base`, the base as installed
  before sidebar edits; a document-carried theme has neither, and the
  `extends` mode refuses, since it has no base to name. The part mode
  names no base, so it never refuses: it diffs against the adjustments
  anchor — `pristine_base` while one is installed, `opened_theme`
  otherwise. The parts fold into the theme a save writes — a
  `.hep` has no spelling for the layered structure. One trap: `Theme` is
  46 KB by value. It and `ThemePart` cross the channel and sit on
  `OpenDoc` **boxed**, and picker/import selections cross as a *name*
  (`ThemeSelection`) with the load itself running on the render thread —
  an unboxed `OpenDoc` overflows document decoding, and a `Theme` moving
  through an async command overflows a tokio worker's 2 MiB stack, both
  in debug builds.
- ~~Adjustments as YAML~~ **Built.** The toggle beside the Adjustments
  heading swaps the tree for a CodeMirror 6 editor (vendored as a
  pre-bundled ES module in `ui/vendor/`, regenerated per `ui/vendor/README.md` —
  the frontend stays no-build-step) holding the scope's adjustments as
  a theme-part document: at document scope the diff of the effective
  theme against the *anchor* base — `pristine_base` while a picker
  base is installed, the new `opened_theme` (captured at open/reload)
  otherwise — and at a patch scope the override part verbatim. Edits
  apply debounced (`load_theme_part` parse, fold over the anchor,
  install — retiring named parts exactly as a sidebar edit does), and
  a parse failure answers an `AdjustmentsError` carrying the
  serde_yaml line/column pulled out of its message (`yaml_location`),
  and the banner below the editor shows the message while a forced
  diagnostic (`setDiagnostics`) marks the spot in the text, until the
  schema linter's next pass replaces it — an edit to fix the problem
  clears its own mark. Two rules keep
  the editor honest as a *projection* rather than a store: any
  `load()` that isn't the follow-up to the editor's own apply re-seeds
  it (the `yamlApplying` flag protects the cursor), and a registry-bar
  action exits YAML mode first. An empty layer serializes to the
  `api_version` header alone — the editor's starting document, and a
  no-op when applied back. The editor is schema-assisted: `ui/yaml-schema.js`
  builds linting (CST syntax errors, then a duck-typed walk of
  agalma's `theme_schema_json`, delivered by the window-independent
  `theme_yaml_schema` command — no ajv, since it compiles validators
  with `new Function`, which the webview's CSP refuses), completion
  (indentation-based, since a half-typed key attaches to the wrong
  CST level) and hover (CST-based)
  directly on the draft-07 schema — no language server. `bestErrors`
  keeps only the most actionable failure at each path (unknown key >
  enum/pattern > const > type) and a `theme_edit` test fails if the schema generator
  ever emits a keyword the walker doesn't handle. `tests/frontend/smoke.mjs`
  exercises the module against a toy schema, off the vendored bundle
  alone.
- **Hover tooltips and zoom/pan.** Tooltips want `with_picking` on the render
  thread and a `pick_at` command; the index answers from the frame on screen,
  so there is nothing to read back.
- **A rasterizing path that skips the IPC.** A wgpu surface on the Tauri window
  behind a transparent webview would avoid the pixel transport entirely
  (`HybridRenderer::with_device` plus `set_target_format`; the sparse-strip
  backend targets a swap chain directly). Known-flickery upstream
  (tauri#9220), and the encoding seam plus draft frames were the cheaper
  answer. Noted so nobody rediscovers it as a first idea.
- **A tab strip for Windows and Linux.** Neither has an OS-level notion of
  window tabs, so there a second document is simply a second window. That is a
  legitimate desktop idiom and it is what ships, but Explorer, Terminal and
  Notepad all draw their own tabs now, so a drawn strip is the eventual answer
  *there* — while macOS keeps the native one. What makes this tractable is that
  it is purely additive: the window is already the unit, so a strip would be a
  way of switching between windows rather than a change to the model.
- **A Window menu listing open documents.** AppKit adds its own tab items to
  the Window menu, but not a document list, and Tauri's menu has to be rebuilt
  to change — so there is no cross-platform way to switch documents from the
  keyboard outside macOS's ⌘⇧[ and ].
- **Staying alive with no windows.** Closing the last window exits, which is
  right on Windows and Linux and not quite right on macOS, where a document app
  normally keeps its menu bar. Preventing the exit risks an app that cannot be
  quit if `ExitRequested` cannot distinguish the two causes, which is worth
  checking before doing it.
- **Per-window dark mode.** Inversion is app-wide — `attach` reports it so a
  new window adopts the mode rather than deciding again from the desktop and
  broadcasting a redraw to every other window. Per-document would mean the
  toggle stops describing what is on screen.
- **Supplying an image or font a document only names.** Both resolve against
  the machine, which on a desktop is the right default. `google-fonts` is
  enabled, but for one caller only: a `_brand.yml` import primes the families
  its `typography.fonts` declares. A document's own fonts are never fetched,
  so a document naming a file or family that is not there draws with the
  fallback (or, for an image, draws nothing), with no way for the viewer to
  fill the gap.

## Cross-references

- `../../src/AGENTS.md` — the `!Send` note this crate's whole shape follows
  from, and the API-level split.
- `../../src/document/AGENTS.md` — what a document carries, and what a format
  major bump means.
- `../../src/backend/mod.rs` — the straight-alpha contract on
  `render_to_buffer`, and `MAX_TEXTURE_DIMENSION`.
- `../../src/window/AGENTS.md` — the *other* host over the same backends, for
  contrast: it owns a surface, this one does not.
- `../hephaestus-wasm/AGENTS.md` — the resize and light/dark conventions this
  crate mirrors, and the font trap that does not apply here.
