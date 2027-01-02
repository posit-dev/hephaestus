# AGENTS.md

Repo-level orientation for working in `hephaestus`. Architecture, module map, and per-module specifics live under `src/AGENTS.md` and the per-folder `AGENTS.md` files below it.

## Project

`hephaestus` is a 2D scene renderer for data visualization. The crate exposes a backend-agnostic scene API, two Vello backends over wgpu — Vello Classic (GPU compute) and Vello Hybrid (sparse strips: path processing on the CPU, a render pipeline on the GPU) — and two vector backends that emit markup rather than pixels: SVG, aimed at editable output, and PDF, aimed at a fixed artifact with its fonts embedded. The one future planned backend is Blend2D (CPU raster). Performance for interactive / real-time updates on dense plots is the design driver. WASM must work.

The crate ships two API levels in the same source tree: a low-level scene API (`SceneBuilder` + primitives + layout) and a high-level plot API (`plot::*` — geoms, scales, and the `PlotComposition` orchestrator) built on top of it. See `src/AGENTS.md` for the split and the rules that govern it.

Six consumers live under `crates/`, each its own workspace: two wasm clients that render a `.hep` document in a browser (`hephaestus-wasm` rasterizes, `hephaestus-svg-wasm` emits markup), `hephaestus-viewer`, a Tauri desktop app for opening documents from a file manager, and three sets of OS shell integrations that give a `.hep` a preview and an icon in the system's file browser — `hephaestus-quicklook` (macOS), `hephaestus-thumbnailer` (Linux, and the shared renderer) and `hephaestus-explorer` (Windows).

## Commands

```sh
cargo build                                              # default features (vello + png)
cargo build --no-default-features                        # core types & traits only — no wgpu pulled in
cargo check --target wasm32-unknown-unknown             # wasm is a supported target; catches GL-backend and dep regressions
cargo clippy --target wasm32-unknown-unknown --no-default-features --features webgl,document-read -- -D warnings  # the WebGL2 build: no wgpu at all
cargo build --no-default-features --features vello,png   # explicit feature combination
cargo build --no-default-features --features vello-hybrid,png  # sparse strips instead of compute shaders
cargo build --features window                            # adds winit + the presentation surface
cargo +1.86 check --no-default-features --features document-write --ignore-rust-version  # renderer-free writer on the oldest supported rustc

cargo test                                               # all tests
cargo test --test smoke                                  # the GPU smoke test (requires a working wgpu adapter)
cargo test --test pick_index                             # hit testing; needs no features at all
cargo test --test table                                  # tables through PlotComposition; --features document adds the round-trip case
cargo test --test image_geom                             # raster images through PlotComposition
cargo test --no-default-features --features vello-hybrid --test hybrid  # the sparse-strips backend, end to end
cargo test --test window_blit                            # the window presentation blit, headless
cargo check --no-default-features --features window,vello-hybrid,png  # presentation with no compute-shader backend
cargo test --features document --test document_roundtrip # plot documents: reflow at unseen sizes
cargo test --no-default-features --features document,svg --test document_svg  # document in, SVG out: the wasm SVG client's pipeline
cargo test --features svg --test svg                     # the vector backend, with and without a codec
cargo test --features theme-yaml --test theme_yaml       # theme-yaml forwarding smoke test — the loader suite lives in agalma
cargo test --features svg,png --test svg
cargo test --features pdf --test pdf                     # the fixed vector backend
cargo test --no-default-features --features pdf,png --test pdf  # …and its one use for a codec: bitmap color glyphs

cargo clippy --all-features --all-targets -- -D warnings # treat warnings as errors
cargo fmt                                                # rustfmt; always run before declaring a task done

cargo run --example hello                                # renders examples/hello.png — visual sanity check
cargo run --example filters --no-default-features --features vello-hybrid,png  # filter layers: drop shadows + blur
cargo run --example deemphasis --no-default-features --features vello-hybrid,png  # geom-level blur as de-emphasis
cargo run --example filter_levels --no-default-features --features vello-hybrid,png  # plot vs geom vs no filter, side by side
cargo run --example glow --no-default-features --features vello-hybrid,png  # a zero-offset DropShadowOnly halo as emphasis
cargo run --example inner_glow_bars --no-default-features --features vello-hybrid,png  # inner glow on geom marks: chiseled bars
cargo run --example svg_export --features svg            # one plot as both SVG and PNG, for side-by-side review
cargo run --example ternary                              # ternary projection: barycentric scatter + mixing path, triangle grid
cargo run --example table --features svg                 # a table beside a plot, as both SVG and PNG
cargo run --example pdf_export --features pdf,vello,png  # the same plot as both PDF and PNG
cargo run --example markdown_measure --features svg,vello-hybrid,png  # markdown table with a rowspanned cell, sized to content; plus a filtered variant as SVG and PNG
cargo run --example theme_gallery                        # every built-in theme against one plot-plus-table composition
cargo run --example table_anatomy                        # an anatomy-chrome table beside a fully-chromed plot, at natural size
cargo run --example sketch                               # a plain plot beside its sketched twin, through the scene mutator
cargo run --example sketch_gallery                       # the sketch mutator's fill styles × settings, one bar plot per cell
cargo run --example sketch_simplify                      # one dense curve at growing simplification tolerances
cargo check --no-default-features --features document-read,svg  # renderer-free: document in, SVG out
cargo check --no-default-features --features document-read,pdf  # …and document in, PDF out
cargo run --example image_formats --features jpeg,tiff,webp  # all four raster writers
cargo run --example image_geom                           # raster images placed in a panel, and in markdown
cargo run --example document_placeholder --features vello-hybrid,document-read,png  # the static picture a page shows while the client boots
cargo run --example document_svg --no-default-features --features document-read,svg  # document in, SVG out, no renderer in the build
cargo run --example window --features window             # live window: resize + hover picking
cargo run --release --example window --features window -- 100000  # same scene at N points
cargo run --release --example window --features window,vello-hybrid -- 200000 hybrid  # sparse strips: no draw cap
cargo run --release --example backend_perf --features vello,vello-hybrid,png -- 100000  # per-frame cost, both backends
```

The wasm render client is a separate workspace, so it builds on its own:

```sh
cargo clippy --target wasm32-unknown-unknown --no-default-features \
  --features webgl,document-read -- -D warnings          # the client's default config
cargo clippy --target wasm32-unknown-unknown --no-default-features \
  --features vello,canvas,document-read -- -D warnings   # its `wgpu-backend` alternative
cd crates/hephaestus-wasm && ./build.sh && node verify-dist.mjs   # assemble + check dist/
cd crates/hephaestus-wasm && node bench/pixel-diff.mjs           # does a native pre-render match the client's frame?
cd crates/hephaestus-wasm && node bench/swap.mjs                 # is first paint immediate, and the swap invisible?
cd crates/hephaestus-wasm && node bench/idle-skip.mjs            # does the idle-frame skip engage, and the skipped frame survive recompositing?
```

The SVG client is a third workspace, and needs no GPU to check anything:

```sh
cargo clippy --target wasm32-unknown-unknown -- -D warnings      # in crates/hephaestus-svg-wasm
cd crates/hephaestus-svg-wasm && ./build.sh && node verify-dist.mjs
```

Its `verify-dist.mjs` renders `www/document.hep` end to end — decode, solve,
shape, emit — because this client needs neither a DOM nor an adapter to draw.
Populate the fixture with `cargo run --example document_save --features
document-write` and copy it into `www/`.

The desktop viewer is a fourth workspace, and the only one that is an
application rather than a library or a bundle:

```sh
cd crates/hephaestus-viewer
cargo clippy --all-targets -- -D warnings
cargo test                       # header, reload classifier, SVG/PDF export — no GPU
cargo test --test render_smoke   # frames and raster export — needs a wgpu adapter
node tests/frontend/verify.mjs    # the frontend, and its seam with Rust
cargo run -- ../../examples/document.hep   # a document straight from the command line
cargo tauri build                # the bundle; also the only way to test double-click
```

Neither `cargo build` nor the tests need the Tauri CLI — the frontend is plain
ES modules with no build step — and none of it joins the parent workspace — though the viewer's `Cargo.toml` path-depends on the parent crate (`hephaestus = { path = "../.." }`), so a build needs the parent checkout.

### The three OS shell integrations

A `.hep` gets a preview and an icon in each platform's file browser, and the
three cost wildly different amounts. Linux and Windows share one renderer —
`hephaestus-thumbnailer`'s library, which the explorer crate path-depends on —
while macOS renders through its own renderer-free build
(`hephaestus-quicklook`: `document-read` + `pdf`, no GPU). They differ
entirely in how the OS is told about it:

| | preview | thumbnail | verified |
| --- | --- | --- | --- |
| macOS | `QLPreviewProvider` | `QLThumbnailProvider` | yes, in Finder |
| Linux | nothing pluggable exists | a `.thumbnailer` data file | renders; not seen in a file manager |
| Windows | `IPreviewHandler` — **reflows** | `IThumbnailProvider` | thumbnail yes, in Explorer; preview pane does not appear |

Two asymmetries worth knowing. **Linux is trivial**: a file naming a command
line, no plugin ABI, no signing — which is also why it is the only one whose
output can be checked from anywhere. **Windows is the only one that can
reflow**, because a preview handler gets a window and resize callbacks where
Quick Look's data reply is a fixed-size document handed over once.

Packaging the app *with* its macOS Quick Look extension is a fifth workspace's
worth of work and one script:

```sh
cd crates/hephaestus-quicklook && cargo test --release && ./build-appex.sh
cd ../hephaestus-viewer && ./package-macos.sh "Apple Development: …"
```

`package-macos.sh` drives `cargo tauri build`, then does the parts the bundler
cannot: build the two `.appex` bundles — a space-bar preview and a Finder
thumbnail — embed them, and re-sign **inside-out**. `qlmanage` verifies neither
on macOS 26 (it crashes on Apple's own data-based extensions), so the preview
is checked by pressing space in Finder and the thumbnail by
`crates/hephaestus-quicklook/verify-thumbnail.swift`, which writes a PNG. Both
are written up in `crates/hephaestus-quicklook/AGENTS.md`.

The other two platforms have their own scripts, neither of which anybody has
run: `crates/hephaestus-viewer/package-linux.sh` (builds the thumbnailer, then
the deb and rpm with it and the MIME declaration installed) and
`package-windows.ps1` (builds the shell-extension DLL, then the NSIS installer
whose hook `regsvr32`s it).

**`crates/hephaestus-explorer/TESTING-WINDOWS.md` is the script to hand to
somebody with a Windows machine.** It is ordered so each step rules out the
ones below it, and it leads with the one open *measurement* in the project
rather than with the untested code: the IPC transport cost that the viewer's
per-platform frame-encoding default rests on, taken from an upstream benchmark
nobody here has reproduced.

One pass through it has happened. Everything on Windows works except **the
preview pane**, which reports that the file cannot be previewed and produces
no diagnostics at all — so the DLL is never activated and the fault is in how
the shell resolves the handler rather than in the handler. The two experiments
that would settle it are in that file's step 8. The transport measurement is
still open: a release build had no console for the trace to print to, which is
fixed.
`tests/frontend/verify.mjs` is the counterpart to the wasm clients' `verify-dist.mjs`: Node
has no DOM, so what it checks is the seam that otherwise fails silently — the
element ids the code looks up, the commands it invokes, the events it listens
for.

`crates/hephaestus-wasm/bench/README.md` covers the startup measurements, what
they mean and how to reproduce them. The headline: with a natively-rendered
picture in the served HTML the plot is on screen at ~57 ms instead of ~185 ms,
and the two frames are bit-identical.

**Always run `cargo fmt` after completing a coding task.** It's the last step before reporting work done, even when the diff looks cosmetically fine — rustfmt catches subtle layout drift (over-long lines, brace style, import ordering) that otherwise piles up across changes.

## Comments

This project **overrides** the usual "default to no comments" guidance. Specifically, for files under `src/`:

- **Every `pub fn` / `pub(crate) fn` gets a doc comment.** Including trivial accessors (`len`, `is_empty`, `id`) — give them one short line.
- **Trait method declarations** (`fn foo(&self);` inside `pub trait Foo`) get docs describing the contract callers can rely on.
- **Trait method implementations** inherit from the trait declaration — don't add per-impl doc comments. Same for `From` / `Default` / `Display` / `Debug` impls unless the impl does something non-obvious.
- **Private `fn`** gets a comment only when the purpose isn't obvious from the name. Lean conservative: a well-named helper is its own documentation.
- **`pub struct` fields and `pub enum` variants** get docs when they're carrying non-obvious meaning.

Style rules (apply everywhere, including comments in `tests/` and `examples/`):

- **Describe purpose, not implementation.** `/// True when the geom holds no rows.` — not `/// Returns true if `self.keys.len() == 0`.`
- **One concise sentence for most fns.** Two or three lines only when there's a non-obvious invariant or interaction with other code.
- **No backwards-facing language.** No "Now", "Previously", "Was", "Used to" (in the historical sense), "no longer", "originally", "legacy", "deprecated". Describe current behavior only.
- **No version markers** ("v1", "v1.5", "v1.6", etc.) in comments. If a planned future behavior is genuinely load-bearing it lives in an issue or planning doc, not the source.
- **No references to current task, callers, PRs, or commit history.** That belongs in the PR description / git log.
- **For builder methods that return `self`**, describe the field being set: `/// Set the patch's outer margin.` — not a restatement of the chaining pattern.
- **Use `///` for items; `//!` for module-level docs.** Inline `//` only inside function bodies for non-obvious WHYs.

`src/plot/geom/resolve.rs` is a good in-codebase template for the geom/resolve style.

## Cargo features

- **`vello`** (default) — the compute-shader GPU rasterizing backend (wgpu + vello + pollster + futures-intrusive + bytemuck).
- **`vello-hybrid`** (off by default) — the sparse-strips GPU backend (wgpu + vello_hybrid + vello_common + glifo + the same support crates). Independent of `vello`: either, both, or neither. Two things it can do that the compute-shader backend cannot — rasterize with binary coverage, which is what an id buffer needs, and size GPU buffers to actual scene content instead of fixed caps, so there is no draw-count ceiling. Measured less than half the wasm bundle size of `vello`. Implies `png` and `skrifa`: a bitmap color glyph (Apple Color Emoji and most Android emoji ship PNG strikes) is read and decoded by this crate rather than by the rasterizer, because the rasterizer's own strike path takes no rotation and paints the strike's colors into the id buffer. See `src/backend/hybrid/AGENTS.md`.
- **`png`** (default) — PNG reader and writer (`png` crate).
- **`jpeg`**, **`tiff`**, **`webp`** (off by default) — the other raster codecs (`jpeg-encoder` + `jpeg-decoder`, `tiff`, `image-webp`). All four live in `src/image/`. Writing consumes the same RGBA8 buffer a `Renderer` produces, so a format costs only its codec — unlike `svg` / `pdf`, which need an alternative render path. Reading normalizes whatever the file holds to that same buffer and hands back a `brush::Image`, which is what `SceneBuilder::draw_image` and `plot::ImageGeom` consume. JPEG is the one format needing two crates, since `jpeg-encoder` cannot decode. All pure Rust and wasm-clean.
- **`google-fonts`** (off by default) — auto-fetch named Google Fonts families on demand. Synchronous network call on cache miss; cache hits are offline. Also pulls in `wuff`, which transcodes a WOFF/WOFF2 font from a source that serves one into the sfnt the rest of the pipeline expects.
- **`serde`** (off by default) — serde derives for the plot theme system, so themes round-trip through JSON or any other serde format. Forwards to `peniko`, `zygos` and `agalma`'s own `serde` features, which covers `Color`, `Cap` and `Join` without derives here.
- **`image-url`** (off by default) — resolve an image named by an `http(s)` URL rather than a filesystem path, wherever a name is looked up: an `ImageGeom` channel, or a markdown `![](…)` tag. Fetches once per process and memoizes, like `google-fonts`; unlike it there is no on-disk cache, so it adds nothing beyond the HTTP client (`ureq`, already optional). Without it a URL is a location this build cannot read, which renders the broken-image placeholder in markdown and nothing at all for a geom row.
- **`window`** (off by default) — live window presentation: an OS window, a wgpu surface, and an event loop with resize and pointer events (`winit`). Requires a rasterizing backend — either one — and `WindowConfig::backend` chooses which. See `src/window/AGENTS.md`.
- **`webgl`** (off by default) — the same sparse-strip rasterizer against a canvas's WebGL2 context instead of wgpu, using `vello_hybrid`'s precompiled GLSL renderer. Pulls **no wgpu at all**, and needs no WebGPU: it runs on browsers that have none, which is the point. Independent of `vello-hybrid`, which is the wgpu flavour of the same rasterizer, and implies `png` and `skrifa` for the same reason it does. Only `wasm32` compiles it — a `WebGl2RenderingContext` exists nowhere else. Brings its own presentation host, `window::WebGlHost`, since there is no surface or swap chain to manage: the canvas is the render target. See `src/backend/hybrid/AGENTS.md`.
- **`canvas`** (off by default) — presentation onto a `<canvas>` already on a page, for a wasm build embedded in a website. Shares the `WindowApp` / `Frame` / `Event` surface and the blit path with `window`, but the page owns the event loop and feeds resize and pointer events in. Requires a rasterizing backend; pulls no winit. Only `wasm32` compiles the host, since `wgpu::SurfaceTarget::Canvas` exists nowhere else. The client built on it is `crates/hephaestus-wasm`.
- **`geom-wkt`**, **`geom-wkb`**, **`geom-geojson`** (off by default) — opt-in parsers for `crate::scales::Geometry`. Each gate enables one of `Geometry::from_wkt` / `from_wkb` / `from_geojson`. Hand-rolled and dependency-free, so toggling them only affects what constructors compile, not the dependency tree.
- **`document-read`**, **`document-write`**, **`document`** (off by default) — plot documents: capture a `PlotComposition` to a self-contained binary file (`.hep` by convention) and rebuild it elsewhere, so a wasm build on a website re-solves the layout at whatever size it has rather than scaling a frozen image. Hand-rolled and dependency-free, like the `geom-*` parsers. Split by direction because a consumer only ever reads; `document` enables both. See `src/document/AGENTS.md`. Adding no dependency of their own, they are also the one useful configuration with no renderer at all: `--no-default-features --features document-write` builds a writer that compiles on rustc 1.86, which `vello` rules out.
- **`svg`** (off by default) — vector output: a `SceneBuilder` that emits SVG text instead of pixels, so it implements `SceneBuilder` and not `Renderer`. The point is *editable* output rather than merely vector output — text arrives as real `<text>` elements naming their font, markdown links as `<a href>`, decorations as `text-decoration`, and a filled-and-stroked mark as one `<path>` rather than two stacked ones. Needs no GPU and adds only `skrifa` (already in the tree via parley, for the glyph-outline fallback), which makes `--no-default-features --features document-read,svg` a renderer-free "document in, SVG out" build on rustc 1.86. Embedding a raster image additionally needs `png`; without it an image is reported and skipped. This is also what `crates/hephaestus-svg-wasm` is built on — a wasm client with no rasteriser at all, which resizes by re-emitting the markup rather than redrawing a canvas. See `src/backend/svg/AGENTS.md`.
- **`pdf`** (off by default) — fixed vector output: a `SceneBuilder` that emits a PDF file. Where `svg` aims at output someone can *edit*, this aims at output that looks the same everywhere — a figure going into a paper, a print pipeline or an archive. So every glyph a plot draws is embedded, always, as a subset font synthesized from the outlines actually used: a few kB rather than the 2.4 MB collection macOS resolves `sans-serif` to, and one code path that also handles CFF faces, variable-font instances and collections, none of which `svg` can embed. Adds `skrifa` (already in the tree via parley) and `flate2` (already there via `png`), so `--no-default-features --features document-read,pdf` is a renderer-free "document in, PDF out" build on rustc 1.86. Unlike `svg` it does not need `png` for raster images — PDF takes raw samples — but it does reach for it to decode a *bitmap* color glyph, which is how most emoji ship; without it those report `PdfWarning::MissingPngFeature`. Three things this expresses that `svg` cannot: real transparency groups, a native Gouraud mesh shading, and color emoji. See `src/backend/pdf/AGENTS.md`.
- **`theme-yaml`** (off by default) — hand-authorable YAML themes: `plot::theme::load_theme` / `load_theme_part` parse a string (`ThemeLoader::file` reads a file), resolving `extends` chains (built-in variant names or relative file paths), the additive palette merge with self-reference substitution, subtree `blank` expansion, and the color / length / margin micro-grammars (`mix(paper, ink, 0.08)`, `0.5 * 11pt`, `[0, 0, inherit, 0]`, …). `export_theme` / `export_theme_diff` serialize back — a full self-contained document, or a sparse overlay emitted with `extends` — the round trip a GUI theme editor needs. `extends: "@name"` routes through a host registry resolver (`ThemeLoader::resolver`), keeping application-level theme naming out of the format; `name` / `description` / `version` are inert metadata keys (returned alongside by `ThemeLoader::load`). `ThemeRegistry` is the standard registry: a folder of drop-in files indexed by their `name:` keys, with `entries()` for pickers, `load(name)` and a `resolver()` for documents. Implementation and format spec (`docs/theme-yaml.md`) live in `agalma` behind its `yaml` feature, re-exported here. Adds `serde_yaml` — the one non-hand-rolled parser dependency in the tree, and now only through agalma.
- **`blend2d`** — a feature placeholder only; no backend code behind it yet. Wired so dependent crates can write `features = ["blend2d"]` once it exists.

The core types and traits compile with `--no-default-features` (no wgpu pulled in), so downstream crates can build on top of `SceneBuilder` without GPU dependencies.

## Out of scope at the crate level

The following belong in higher layers or other crates and should not land here:

- **Animation runtime** — picking reports hits (see `src/AGENTS.md`) and the `window` feature delivers them to an event handler, but tweening states and animation scheduling live in the host.
- **Filter effects beyond the `filter.rs` set** — filter graphs, color matrices, turbulence, etc. `SceneBuilder::push_filter_layer` covers blur and drop shadow only, and only the sparse-strips backend renders them (other backends degrade to an unfiltered layer). Anything richer lives in the host.
- **Font selection / loading at the `SceneBuilder` level** — the scene API consumes already-positioned glyphs. Shaping and font discovery live in the `text` module (parley-backed); a host that wants its own shaper can replace it behind the `TextRun` / `draw_text` surface.

The `plot/` module is in-scope: it is the high-level layer inside this crate that builds on the low-level surface. Out-of-scope means "not in this crate", not "not in this layer".

## Releasing

A `v*` tag triggers two workflows. `release.yml` publishes to both registries:
its `crate` job sends this crate to crates.io and its `npm` job sends the wasm
client to npm as `hephaestus-wasm`. Both authenticate by OIDC — no stored
tokens — and both refuse to run unless the tag matches the version they are
about to publish. `release-viewer.yml` builds the desktop viewer's installers
for macOS, Linux and Windows and attaches them, with a `SHA256SUMS`, to a
GitHub Release on the tag. Every job in both files checks the tag against the
version it is about to ship before doing anything expensive.

### Cutting a release

1. **Bump the version in all four manifests**, to the same number:
   `Cargo.toml`, `crates/hephaestus-wasm/Cargo.toml`,
   `crates/hephaestus-svg-wasm/Cargo.toml` and
   `crates/hephaestus-viewer/Cargo.toml`. The viewer's `tauri.conf.json`
   declares no version, so the bundler uses its crate version — which is also
   what `release-viewer.yml` checks the tag against.
2. **Regenerate the lockfiles.** `Cargo.lock` is tracked and records this
   crate's own version, so a bump leaves it stale; the viewer's
   `crates/hephaestus-viewer/Cargo.lock` is likewise. Any resolving command
   rewrites them — `cargo metadata --no-deps` does not, since it skips
   resolution.
3. **Promote `## Unreleased` in `CHANGELOG.md`** to the version number.
4. **Commit, push to `main`, and let `check.yml` finish green.** A tag
   triggers the release workflows alone, and `release.yml` runs the test
   suite but not clippy, the feature-isolation passes, or either MSRV job —
   and `release-viewer.yml` runs no tests at all. Those run only on the way
   to main, so tagging an unchecked commit skips them entirely.
5. **Tag, and push the tag:**

   ```sh
   git tag v0.2.0
   git push origin v0.2.0
   ```

   Creating the GitHub Release by hand is not required and not useful here:
   `release-viewer.yml`'s last job creates it to hold the installers. A `-dev`
   or `-rc` tag marks it (and the npm packages) as a prerelease.

### One version, four manifests

The crate's version, the two npm packages' and the viewer's live in separate
files, and every guard checks against the tag: `v0.2.0` needs all four
manifests to read `0.2.0` or the mismatched job fails. They are in lockstep
deliberately, since the wasm clients and the viewer are views onto this crate
rather than things with their own release cycles.

The publishes are otherwise independent — each consumer depends on this crate
by path, not by version — so ordering does not matter. It does mean a
*fraction* of a release is a reachable state, and not one a retry fixes:
crates.io refuses a version it already has, and an npm version cannot be
reused. (The viewer side is forgiving: its artifacts are files on a GitHub
Release, which can be deleted and re-cut against the same tag.) Recovering
means publishing the failed part by hand, or bumping all four and cutting
again.

Each npm package needs its own one-time trusted-publisher registration naming
`release.yml`, and its own GitHub environment — `npm` and `npm-svg`. A missing
registration fails only that job, with the rest of the release already through.

### The viewer release, and why it is a second workflow

`release-viewer.yml` runs the three `package-*` scripts in
`crates/hephaestus-viewer` on their native runners — macOS (Apple Silicon),
Ubuntu, Windows — verifies the outputs, and assembles the GitHub Release. It
is a separate file rather than more jobs in `release.yml` for the same reason
`release.yml` is separate from `check.yml`, one level down: the macOS job
handles signing certificates, and certificates are stored secrets — the one
place in either file the OIDC-only trust model does not reach. Keeping them
out of the file the npm and crates.io trusted-publisher registrations name
keeps that file's surface at OIDC only. The secrets live behind a
`viewer-release` GitHub environment, which should have required reviewers, so
a pushed tag alone cannot sign.

Without the Apple secrets the macOS job signs ad hoc and skips notarization,
and the Windows installer ships unsigned — both deliberate, since the Linux
and Windows packaging scripts have never run on their target platforms and
the first tags are how that gets found out. The secrets the signed
configuration needs are listed in a comment at the top of
`release-viewer.yml`.

### Why releasing is its own workflow

npm and crates.io both register a trusted publisher by *workflow filename*. A
publish job inside `check.yml` would mean every change to the everyday check
workflow touches something that can publish. `release.yml` runs on nothing but
a tag, which keeps that surface as small as the trust model allows.

Each registry needs one-time setup: a GitHub environment — `crates-io`, `npm`
and `npm-svg` — and a trusted publisher naming `release.yml`.

See `crates/hephaestus-wasm/AGENTS.md` for the npm side in detail.

## Where to look next

- **`docs/filters.md`** — filter effects end to end: the three levels (vocabulary, conversion, scene enum), the per-backend support matrix, and the rules for adding primitives.
- **`src/backend/svg/AGENTS.md`** — the vector backend: why text is `textLength` rather than per-glyph positions, and what degrades.
- **`src/backend/pdf/AGENTS.md`** — the fixed vector backend: why the embedded font is synthesized rather than sliced, the pattern-matrix trap, and why this is the first backend that draws a mesh correctly.
- **`src/AGENTS.md`** — code architecture: API levels, two-trait split, intersection-of-backends rule, picking model, module map.
- **Per-module `AGENTS.md` files** under `src/scene/`, `src/backend/`, `src/backend/vello/`, `src/backend/hybrid/`, `src/layout/`, `src/composition/`, `src/document/`, `src/primitives/`, `src/plot/`, `src/plot/geom/`, `src/image/`, `src/text/`, `src/text/rich/`, `src/window/`.
- **`../zygos/AGENTS.md`** — the scales crate (the `zygos` crates.io dependency, re-exported here as `crate::scales` and `crate::color`; the sibling checkout is for developing the two together): scale primitives, break algorithms, and the color types.
- **`../graphe/`** — the markdown crate (crates.io dependency, re-exported as `text::rich::parser` / `text::rich::reduce`; the sibling checkout is for developing the two together): marquee-flavoured markdown → rich event stream (`graphe::parser`) and the style cascade (`graphe::reduce`), re-exported as `text::rich::parser` / `text::rich::reduce`. Renderer-free by construction so consumers like ggsql's HTML table writer can parse markdown without a scene renderer.
- **`../agalma/AGENTS.md`** — the theme crate (sibling checkout): the whole theme tree (`Theme` / `ThemePart`, elements, cascades, table and plot sub-themes, built-in variants), the styling vocabulary, the rich-text style sheets, and the YAML theme loader / exporter (`yaml` feature), re-exported here through `crate::plot::theme` and `crate::text::rich`.
- **`crates/hephaestus-wasm/AGENTS.md`** — the wasm render client: the Rust/JS split, why WebGPU is required, and why fonts are the thing that surprises people.
- **`crates/hephaestus-svg-wasm/AGENTS.md`** — the wasm SVG client: the same documents with no rasteriser, what dropping it deletes, why picking is the DOM, and the one font trap that is this client's alone.
- **`crates/hephaestus-viewer/AGENTS.md`** — the desktop viewer: why one thread owns every document and one window shows one document, the frame wire format and the transport risk behind it, and the four ways a file gets opened.
- **`crates/hephaestus-quicklook/AGENTS.md`** — the macOS Quick Look extensions: how one renderer-free PDF build becomes both a Finder preview and a thumbnail, the `Info.plist` keys that are required and undocumented, and why `qlmanage` verifies neither.
- **`crates/hephaestus-thumbnailer/AGENTS.md`** — the Linux thumbnailer, which is a data file naming a command line and therefore the cheapest shell integration by a wide margin; also the renderer the Windows extensions share.
- **`crates/hephaestus-explorer/AGENTS.md`** — the Windows Explorer extensions: a thumbnail handler and the one preview in the repo that can *reflow*, plus the two DIB conversions that fail silently. Type-checked, never run.

## Help / feedback

- `/help` — Claude Code help.
- File issues at https://github.com/anthropics/claude-code/issues.
