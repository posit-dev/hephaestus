//! The render thread: one thread that owns every open document, the renderer,
//! and the watcher.
//!
//! Not a design choice so much as the only shape available. A
//! [`PlotComposition`](hephaestus::plot::PlotComposition) memoizes shaped text
//! behind `RefCell`/`Rc`, which makes it neither `Send` nor `Sync` — so it can
//! be put in no `tauri::State`, guarded by no mutex, and moved to no other
//! thread once it exists. Confining all of it to one thread and talking to
//! that thread over a channel is what makes the rest of the app ordinary.
//!
//! It pays off twice over. `hephaestus::text`'s font collection is behind a
//! global mutex and its layout context is thread-local, so a single renderer
//! thread contends with nobody and keeps both warm across frames.

pub mod doc;
pub mod export;
pub mod frame;
pub mod session;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc;

use hephaestus::backend::hybrid::HybridRenderer;
use hephaestus::backend::MAX_TEXTURE_DIMENSION;
use hephaestus::geometry::Size;
use hephaestus::pick::PickIndexScene;
use hephaestus::plot::theme::{LoadedTheme, Theme, ThemeLoader, ThemePart, ThemeSearchPath};
use hephaestus::png::{encode_png, PngCompression};
use hephaestus::scene::recording::RecordingScene;
use hephaestus::scene::SceneBuilder;
use hephaestus::Renderer;
use tauri::{AppHandle, Emitter, Manager};

use crate::channel::{Attachment, FrameSpec, OpenFailure, OpenOutcome, Request, TabId, TabInfo};
use crate::error::{retryable, ViewerError};
use crate::render::doc::LabelEdits;
use crate::watch::{self, Watch};
use doc::OpenDoc;
use frame::{Encoding, FrameHeader, FrameStatus, FLAG_DRAFT, HEADER_LEN};

/// Emitted after a document has been re-read from disk. Payload is the
/// document's fresh [`TabInfo`]; the frontend answers by asking for a frame.
pub const EVENT_RELOADED: &str = "document-reloaded";

/// Emitted when a re-read failed for good. The document on screen is still
/// the last one that read cleanly.
pub const EVENT_RELOAD_FAILED: &str = "document-reload-failed";

/// Emitted once per document when another window's theme was installed on
/// it. Payload is the document's [`TabInfo`]; a window showing it redraws
/// and re-reads its sidebar, exactly as it answers a reload.
pub const EVENT_THEME_APPLIED: &str = "theme-applied";

/// Start the render thread and return the handle to its inbox.
pub fn spawn(app: AppHandle) -> mpsc::Sender<Request> {
    let (sender, receiver) = mpsc::channel();
    let own_sender = sender.clone();
    std::thread::Builder::new()
        .name("hephaestus-render".into())
        // Reading a document deserializes the theme tree, whose serde
        // recursion overflows a default 2 MiB stack in debug builds —
        // the same depth the test suite's big_stack helper allows for.
        // One thread, and the pages commit lazily.
        .stack_size(32 * 1024 * 1024)
        .spawn(move || run(receiver, own_sender, app))
        .expect("the render thread is the app; there is nothing to run without it");
    sender
}

/// The thread body: take a request, take everything else already queued behind
/// it, and work through the batch.
fn run(receiver: mpsc::Receiver<Request>, sender: mpsc::Sender<Request>, app: AppHandle) {
    let mut worker = Worker::new(app, sender);
    while let Ok(first) = receiver.recv() {
        let mut batch = vec![first];
        batch.extend(receiver.try_iter());
        if worker.dispatch(batch) {
            break;
        }
    }
}

/// Everything the render thread owns.
struct Worker {
    app: AppHandle,
    /// A handle to its own inbox, for the delayed retry of a reload.
    sender: mpsc::Sender<Request>,
    /// Open documents, in tab order.
    docs: Vec<OpenDoc>,
    next_id: u32,
    /// Whether the inverted theme is in use. A window-wide preference rather
    /// than a per-document one, so a new tab opens in the mode already shown.
    dark: bool,
    encoding: Encoding,
    /// Built on first use, so a machine with no adapter still opens documents
    /// and still exports SVG and PDF.
    renderer: Option<HybridRenderer>,
    /// Why the renderer could not be built, remembered so the adapter is asked
    /// for once rather than once per frame.
    renderer_error: Option<String>,
    watch: Watch,
    /// Reused pixel buffer for the encoding path, where the pixels are an
    /// intermediate rather than the thing handed back.
    pixels: Vec<u8>,
    /// Report what each frame cost on stderr.
    trace: bool,
}

impl Worker {
    fn new(app: AppHandle, sender: mpsc::Sender<Request>) -> Self {
        Self {
            app,
            watch: Watch::new(sender.clone()),
            sender,
            docs: Vec::new(),
            next_id: 1,
            dark: false,
            encoding: Encoding::resolve(),
            renderer: None,
            renderer_error: None,
            pixels: Vec::new(),
            trace: std::env::var_os("HEPHAESTUS_VIEWER_TRACE").is_some(),
        }
    }

    /// Work through one batch of requests. Returns whether to stop.
    ///
    /// Frames are coalesced here and nowhere else. A resize drag queues one
    /// per pointer move and only the last describes the size the window
    /// actually has, so every earlier one for the same tab is answered
    /// [`FrameStatus::Superseded`] without being drawn. Everything that is not
    /// a frame runs in arrival order, which is what keeps a theme change from
    /// being overtaken by the frame that should follow it.
    fn dispatch(&mut self, batch: Vec<Request>) -> bool {
        let mut newest: HashMap<TabId, usize> = HashMap::new();
        for (index, request) in batch.iter().enumerate() {
            if let Request::Frame { tab, .. } = request {
                newest.insert(*tab, index);
            }
        }

        for (index, request) in batch.into_iter().enumerate() {
            match request {
                Request::Frame { tab, spec, reply } => {
                    let bytes = if newest.get(&tab) == Some(&index) {
                        self.frame(tab, spec)
                    } else {
                        FrameHeader::empty(FrameStatus::Superseded, tab.0, spec.seq)
                            .with_payload(&[])
                    };
                    let _ = reply.send(bytes);
                }
                Request::Open { paths, reply } => {
                    let _ = reply.send(Ok(self.open(paths)));
                }
                Request::Close { tab } => self.close(tab),
                Request::SetDark { dark, reply } => {
                    self.set_dark(dark);
                    let _ = reply.send(Ok(()));
                }
                Request::Export {
                    tab,
                    spec,
                    path,
                    reply,
                } => {
                    let _ = reply.send(self.export(tab, &spec, &path));
                }
                Request::ExportAll { spec, dir, reply } => {
                    let _ = reply.send(Ok(self.export_all(&spec, &dir)));
                }
                Request::CopyPayloads {
                    tab,
                    geometry,
                    reply,
                } => {
                    let _ = reply.send(self.copy_payloads(tab, geometry));
                }
                Request::Attach { tab, reply } => {
                    let document = tab
                        .and_then(|tab| self.docs.iter().find(|doc| doc.id == tab))
                        .map(tab_info);
                    let _ = reply.send(Ok(Attachment {
                        document,
                        dark: self.dark,
                    }));
                }
                Request::Reload { tab, attempt } => self.reload(tab, attempt),
                Request::GetTheme { tab, scope, reply } => {
                    let result = self
                        .docs
                        .iter()
                        .find(|doc| doc.id == tab)
                        .ok_or(ViewerError::NoSuchTab(tab.0))
                        .and_then(|doc| doc.theme_json_for(scope.as_deref()));
                    let _ = reply.send(result);
                }
                Request::SetTheme {
                    tab,
                    scope,
                    theme,
                    dirty,
                    reply,
                } => {
                    let result = self.set_theme(tab, scope, theme, dirty);
                    if result.is_ok() {
                        self.retitle(tab);
                    }
                    let _ = reply.send(result);
                }
                Request::ApplyTheme {
                    tab,
                    selection,
                    scope,
                    reply,
                } => {
                    let result = self.apply_theme(tab, selection, scope);
                    if result.is_ok() {
                        self.retitle(tab);
                    }
                    let _ = reply.send(result);
                }
                Request::ApplyThemeToAll { tab, reply } => {
                    let _ = reply.send(self.apply_theme_to_all(tab));
                }
                Request::RevertToOriginal { tab, reply } => {
                    let result = self
                        .docs
                        .iter_mut()
                        .find(|doc| doc.id == tab)
                        .ok_or(ViewerError::NoSuchTab(tab.0))
                        .and_then(|doc| {
                            let bytes = doc.bytes.clone();
                            doc.reload(bytes)
                        });
                    if result.is_ok() {
                        self.retitle(tab);
                    }
                    let _ = reply.send(result);
                }
                Request::RemoveThemePart {
                    tab,
                    index,
                    scope,
                    reply,
                } => {
                    let result = self
                        .docs
                        .iter_mut()
                        .find(|doc| doc.id == tab)
                        .ok_or(ViewerError::NoSuchTab(tab.0))
                        .and_then(|doc| match &scope {
                            None => Ok(doc.remove_theme_part(index)),
                            Some(patch) => doc.remove_patch_part(patch, index),
                        });
                    if matches!(result, Ok(true)) {
                        self.retitle(tab);
                    }
                    let _ = reply.send(result);
                }
                Request::GetThemeInfo { tab, scope, reply } => {
                    let result = self
                        .docs
                        .iter()
                        .find(|doc| doc.id == tab)
                        .ok_or(ViewerError::NoSuchTab(tab.0))
                        .and_then(|doc| doc.theme_info_json_for(scope.as_deref()));
                    let _ = reply.send(result);
                }
                Request::ExportTheme {
                    tab,
                    mode,
                    meta,
                    reply,
                } => {
                    let result = self
                        .docs
                        .iter()
                        .find(|doc| doc.id == tab)
                        .ok_or(ViewerError::NoSuchTab(tab.0))
                        .and_then(|doc| {
                            doc.export_theme_yaml(mode, &meta)
                                .map(|yaml| (yaml, doc.title()))
                        });
                    let _ = reply.send(result);
                }
                Request::GetAdjustmentsYaml { tab, scope, reply } => {
                    let result = self
                        .docs
                        .iter()
                        .find(|doc| doc.id == tab)
                        .ok_or(ViewerError::NoSuchTab(tab.0))
                        .and_then(|doc| doc.adjustments_yaml(scope.as_deref()));
                    let _ = reply.send(result);
                }
                Request::ApplyAdjustmentsYaml {
                    tab,
                    scope,
                    yaml,
                    reply,
                } => {
                    let result = self
                        .docs
                        .iter_mut()
                        .find(|doc| doc.id == tab)
                        .ok_or_else(|| {
                            crate::channel::AdjustmentsError::message(
                                ViewerError::NoSuchTab(tab.0).to_string(),
                            )
                        })
                        .and_then(|doc| doc.apply_adjustments_yaml(scope.as_deref(), &yaml));
                    if result.is_ok() {
                        self.retitle(tab);
                    }
                    let _ = reply.send(result);
                }
                Request::GetLabels { tab, scope, reply } => {
                    let result = self
                        .docs
                        .iter()
                        .find(|doc| doc.id == tab)
                        .ok_or(ViewerError::NoSuchTab(tab.0))
                        .and_then(|doc| doc.labels_json_for(scope.as_deref()));
                    let _ = reply.send(result);
                }
                Request::SetLabels {
                    tab,
                    scope,
                    labels,
                    dirty,
                    reply,
                } => {
                    let result = self.set_labels(tab, scope, labels, dirty);
                    if result.is_ok() {
                        self.retitle(tab);
                    }
                    let _ = reply.send(result);
                }
                Request::PickTheme { tab, x, y, reply } => {
                    let result = self
                        .docs
                        .iter()
                        .find(|doc| doc.id == tab)
                        .ok_or(ViewerError::NoSuchTab(tab.0))
                        .map(|doc| match doc.pick_at(x, y) {
                            Some((path, patch)) => {
                                serde_json::json!({ "path": path, "patch": patch })
                            }
                            None => serde_json::Value::Null,
                        });
                    let _ = reply.send(result);
                }
                Request::ListScopes { tab, reply } => {
                    let result = self
                        .docs
                        .iter()
                        .find(|doc| doc.id == tab)
                        .ok_or(ViewerError::NoSuchTab(tab.0))
                        .map(|doc| {
                            serde_json::to_value(doc.comp.scope_tree())
                                .expect("ScopeEntry serializes infallibly")
                        });
                    let _ = reply.send(result);
                }
                Request::ScopeRect { tab, id, reply } => {
                    let result = self
                        .docs
                        .iter()
                        .find(|doc| doc.id == tab)
                        .map(|doc| doc.scope_rect_css(&id))
                        .ok_or(ViewerError::NoSuchTab(tab.0));
                    let _ = reply.send(result);
                }
                Request::LabelSlots { tab, scope, reply } => {
                    let result = self
                        .docs
                        .iter()
                        .find(|doc| doc.id == tab)
                        .ok_or(ViewerError::NoSuchTab(tab.0))
                        .map(|doc| {
                            doc.label_slots_css(scope.as_deref()).map(|slots| {
                                serde_json::to_value(slots).expect("LabelSlots serializes")
                            })
                        });
                    let _ = reply.send(result);
                }
                Request::LabelEditBegin {
                    tab,
                    scope,
                    field,
                    reply,
                } => {
                    let result = self
                        .docs
                        .iter_mut()
                        .find(|doc| doc.id == tab)
                        .ok_or(ViewerError::NoSuchTab(tab.0))
                        .map(|doc| doc.begin_label_session(scope, field));
                    let _ = reply.send(result);
                }
                Request::LabelEditOp { tab, op, reply } => {
                    if self.trace {
                        eprintln!("label op tab={} {op:?}", tab);
                    }
                    let result = self
                        .docs
                        .iter_mut()
                        .find(|doc| doc.id == tab)
                        .ok_or(ViewerError::NoSuchTab(tab.0))
                        .map(|doc| doc.session_op(op));
                    let _ = reply.send(result);
                }
                Request::LabelEditEnd { tab, commit, reply } => {
                    if self.trace {
                        eprintln!("label session end tab={} commit={commit}", tab);
                    }
                    let result = self
                        .docs
                        .iter_mut()
                        .find(|doc| doc.id == tab)
                        .ok_or(ViewerError::NoSuchTab(tab.0))
                        .map(|doc| doc.end_label_session(commit));
                    let _ = reply.send(result);
                }
                Request::Save { tab, reply } => {
                    let result = match self.docs.iter_mut().find(|doc| doc.id == tab) {
                        Some(doc) => doc.save(),
                        None => Err(ViewerError::NoSuchTab(tab.0)),
                    };
                    if result.is_ok() {
                        self.retitle(tab);
                    }
                    let _ = reply.send(result);
                }
                Request::Shutdown => return true,
            }
        }
        false
    }

    /// Read each path and open a tab for it.
    ///
    /// A path already open is answered with the tab it already has rather than
    /// a second copy of it, which is what makes double-clicking the same file
    /// twice behave the way a document app should.
    fn open(&mut self, paths: Vec<PathBuf>) -> OpenOutcome {
        let mut opened = Vec::new();
        let mut failed = Vec::new();

        for path in paths {
            // The canonical form is the identity: it is what recognizes a
            // re-open through a different spelling, and what the watcher's
            // event paths can be compared against.
            let path = std::fs::canonicalize(&path).unwrap_or(path);

            if let Some(existing) = self.docs.iter().find(|doc| doc.path == path) {
                opened.push(tab_info(existing));
                continue;
            }

            let result = std::fs::read(&path)
                .map_err(|error| ViewerError::io(&path, error))
                .and_then(|bytes| {
                    OpenDoc::open(TabId(self.next_id), path.clone(), bytes, self.dark)
                });

            match result {
                Ok(doc) => {
                    self.next_id += 1;
                    self.watch.add(&doc.path, doc.id);
                    opened.push(tab_info(&doc));
                    self.docs.push(doc);
                }
                Err(error) => failed.push(OpenFailure {
                    path: path.display().to_string(),
                    message: error.to_string(),
                }),
            }
        }

        OpenOutcome { opened, failed }
    }

    /// Forget a document and stop watching for changes to it.
    fn close(&mut self, tab: TabId) {
        if let Some(index) = self.docs.iter().position(|doc| doc.id == tab) {
            let doc = self.docs.remove(index);
            self.watch.remove(&doc.path);
        }
    }

    /// Replace one document's base theme with `theme`, decoded from JSON.
    ///
    /// `locale` is carried over from the document's current theme rather
    /// than taken from `theme`: it isn't part of the schema the sidebar
    /// edits, and the sidebar re-sends only what it loaded — `locale`
    /// included, unless a stale frontend drops it. (`rich_text` needs no
    /// such care: it serializes now, and a sidebar that doesn't edit it
    /// round-trips it untouched.)
    fn set_theme(
        &mut self,
        tab: TabId,
        scope: Option<String>,
        theme: serde_json::Value,
        dirty: bool,
    ) -> Result<(), ViewerError> {
        let doc = self
            .docs
            .iter_mut()
            .find(|doc| doc.id == tab)
            .ok_or(ViewerError::NoSuchTab(tab.0))?;

        match scope {
            None => {
                let mut theme: Theme = serde_json::from_value(theme)
                    .map_err(|e| ViewerError::Rejected(format!("not a valid theme: {e}")))?;
                theme.locale = doc.base_theme().locale.clone();

                doc.set_base_theme(theme);
            }
            Some(patch) => {
                // Null clears the patch's override; anything else must be a
                // ThemePart — the sparse, all-optional mirror of a Theme.
                let part: Option<ThemePart> = if theme.is_null() {
                    None
                } else {
                    Some(serde_json::from_value(theme.clone()).map_err(|e| {
                        let payload = theme.to_string();
                        let payload = payload.chars().take(500).collect::<String>();
                        ViewerError::Rejected(format!(
                            "not a valid theme part: {e} — payload: {payload}"
                        ))
                    })?)
                };
                doc.set_patch_theme(&patch, part)?;
            }
        }
        // The install marks dirty unconditionally; the sidebar knows
        // better — an undo back to the saved theme is not an unsaved edit.
        doc.dirty = dirty;
        Ok(())
    }

    /// Load the theme a picker selection or import names and apply it
    /// to one document: a full theme replaces the base, a theme part
    /// layers over it. Runs here rather than on the command side
    /// because the loaded theme is 46 KB by value — moving one through
    /// an async command overflows a tokio worker's 2 MiB stack in a
    /// debug build.
    ///
    /// The registry scan repeats what `list_themes` just did; it is a
    /// directory read plus a YAML header parse per file, and it means
    /// a theme edited on disk between the picker's scan and the click
    /// is applied as it now reads.
    fn apply_theme(
        &mut self,
        tab: TabId,
        selection: crate::channel::ThemeSelection,
        scope: Option<String>,
    ) -> Result<serde_json::Value, ViewerError> {
        use crate::channel::{BaseOrigin, ThemeSelection};
        let doc = self
            .docs
            .iter_mut()
            .find(|doc| doc.id == tab)
            .ok_or(ViewerError::NoSuchTab(tab.0))?;
        if matches!(selection, ThemeSelection::Document) {
            if scope.is_some() {
                return Err(ViewerError::Rejected(
                    "a patch inherits the composition's base theme".into(),
                ));
            }
            return match doc.restore_doc_theme() {
                true => Ok(serde_json::json!({ "kind": "base", "name": "document" })),
                false => Err(ViewerError::Rejected(
                    "the base is already the document's own theme".into(),
                )),
            };
        }
        let (loaded, origin, font_warnings) = match selection {
            ThemeSelection::Builtin(name) => {
                (builtin_theme(name)?, BaseOrigin::Builtin(name), Vec::new())
            }
            ThemeSelection::Registry(name) => {
                let registry = theme_registry()?;
                let loaded = registry
                    .load(&name)
                    .map_err(|e| ViewerError::Rejected(e.to_string()))?;
                (loaded, BaseOrigin::Registry(name), Vec::new())
            }
            ThemeSelection::ImportFile(path) => {
                let (loaded, warnings) = load_import(&path)?;
                (loaded, BaseOrigin::File(path), warnings)
            }
            ThemeSelection::Document => unreachable!("handled above"),
        };
        match loaded {
            LoadedTheme::Theme(theme) => {
                if scope.is_some() {
                    return Err(ViewerError::Rejected(
                        "a patch inherits the composition's base theme".into(),
                    ));
                }
                let name = origin.label();
                doc.install_base_theme(theme, origin);
                Ok(serde_json::json!({ "kind": "base", "name": name, "fonts": font_warnings }))
            }
            LoadedTheme::Part(part) => {
                let name = origin.label();
                match &scope {
                    None => doc.push_theme_part(Box::new(part), name.clone()),
                    Some(patch) => doc.push_patch_part(patch, Box::new(part), name.clone())?,
                }
                Ok(serde_json::json!({ "kind": "part", "name": name }))
            }
        }
    }

    /// Install `tab`'s whole base-theme state — base, layered parts and
    /// provenance — on every other open document, and answer how many
    /// took it. Each window showing one is told and retitled: only the
    /// window that asked knows it happened, and a changed document
    /// carries the dirty star.
    fn apply_theme_to_all(&mut self, tab: TabId) -> Result<usize, ViewerError> {
        let stack = self
            .docs
            .iter()
            .find(|doc| doc.id == tab)
            .ok_or(ViewerError::NoSuchTab(tab.0))?
            .theme_stack();
        let mut applied = Vec::new();
        for doc in &mut self.docs {
            if doc.id == tab {
                continue;
            }
            doc.adopt_theme(stack.clone());
            applied.push(doc.id);
        }
        for id in &applied {
            self.retitle(*id);
            if let Some(doc) = self.docs.iter().find(|doc| doc.id == *id) {
                let _ = self.app.emit(EVENT_THEME_APPLIED, tab_info(doc));
            }
        }
        Ok(applied.len())
    }

    /// Replace one document's labels with the sidebar's edits.
    ///
    /// Routing — root chrome versus the single plot — is recomputed from
    /// the document's own structure inside [`LabelEdits`], so the JSON
    /// carries text only. As with [`Self::set_theme`], the sidebar's
    /// `dirty` wins over the unconditional mark the install makes.
    fn set_labels(
        &mut self,
        tab: TabId,
        scope: Option<String>,
        labels: serde_json::Value,
        dirty: bool,
    ) -> Result<(), ViewerError> {
        let doc = self
            .docs
            .iter_mut()
            .find(|doc| doc.id == tab)
            .ok_or(ViewerError::NoSuchTab(tab.0))?;

        doc.set_labels_for(scope.as_deref(), LabelEdits::from_json(&labels)?)?;
        doc.dirty = dirty;
        Ok(())
    }

    /// Switch every open document between its theme and the inverted form.
    fn set_dark(&mut self, dark: bool) {
        self.dark = dark;
        for doc in &mut self.docs {
            doc.set_dark(dark);
        }
    }

    /// Reflect a document's unsaved edits — theme or labels — in its
    /// window's title.
    ///
    /// The star is the only dirty indicator: the sidebar carries no save
    /// button of its own, so the title bar is where an altered document
    /// says so. A no-op for a document no window is showing.
    fn retitle(&self, tab: TabId) {
        let Some(doc) = self.docs.iter().find(|doc| doc.id == tab) else {
            return;
        };
        // The close-confirm reads its copy on the main thread, and needs it
        // even while no window is showing the document — see DirtyTabs.
        self.app
            .state::<crate::windows::DirtyTabs>()
            .set(tab, doc.dirty);
        let Some(label) = crate::windows::label_showing(&self.app, tab) else {
            return;
        };
        if let Some(window) = self.app.get_webview_window(&label) {
            let title = doc.title();
            let _ = window.set_title(&if doc.dirty {
                format!("{title} *")
            } else {
                title
            });
        }
    }

    /// Draw one frame, reporting whatever happened inside the header.
    fn frame(&mut self, tab: TabId, spec: FrameSpec) -> Vec<u8> {
        let started = std::time::Instant::now();
        let result = self.draw(tab, spec);
        if self.trace {
            let elapsed = started.elapsed().as_secs_f64() * 1000.0;
            match &result {
                Ok(bytes) => eprintln!(
                    "frame tab={} seq={} {}x{} @{:.0}dpi{} {:?} {} bytes in {elapsed:.1}ms",
                    tab,
                    spec.seq,
                    spec.width,
                    spec.height,
                    spec.dpi,
                    if spec.draft { " draft" } else { "" },
                    self.encoding,
                    bytes.len(),
                ),
                Err(error) => eprintln!(
                    "frame tab={} seq={} failed in {elapsed:.1}ms: {error}",
                    tab, spec.seq
                ),
            }
        }
        match result {
            Ok(bytes) => bytes,
            Err(ViewerError::NoSuchTab(_)) => {
                FrameHeader::empty(FrameStatus::NoSuchTab, tab.0, spec.seq).with_payload(&[])
            }
            Err(error) => frame::error_frame(tab.0, spec.seq, &error.to_string()),
        }
    }

    fn draw(&mut self, tab: TabId, spec: FrameSpec) -> Result<Vec<u8>, ViewerError> {
        if !self.docs.iter().any(|doc| doc.id == tab) {
            return Err(ViewerError::NoSuchTab(tab.0));
        }
        let (width, height, dpi) = frame_geometry(&spec)?;
        self.start_renderer()?;

        // Three disjoint fields, borrowed at once: the renderer draws, the
        // document is what it draws, and the scratch buffer is where an
        // encoded frame's pixels land on the way.
        let renderer = self
            .renderer
            .as_mut()
            .expect("start_renderer returned without one");
        let doc = self
            .docs
            .iter_mut()
            .find(|doc| doc.id == tab)
            .expect("checked above");

        let background = doc.background();
        let size = Size::new(f64::from(width), f64::from(height));
        renderer.scene().clear();
        doc.comp.render(renderer.scene(), size, dpi);

        // A second, CPU-only recording of the same composition purely to
        // build a hit index for `PickTheme` to query later. Harmless to
        // record every frame, drawn or not: the layout only re-solves when
        // the size or dpi actually changed (which it did not, four lines up),
        // so this is a vector replay of an already-solved layout rather than
        // a second layout pass.
        let mut pick_scene = PickIndexScene::new(RecordingScene::new(), true);
        doc.comp.render(&mut pick_scene, size, dpi);
        doc.record_pick(pick_scene, spec);
        // The session reads its label's retained layout off the frame
        // just recorded.
        doc.refresh_session();

        // In-render label editing: paint the selection and caret over
        // the plot, straight into the scene about to be rasterised.
        if let Some((selection, cursor)) = doc.session_overlay() {
            use hephaestus::brush::Brush;
            use hephaestus::geometry::{Affine, Shape};
            use hephaestus::path::FillRule;
            use hephaestus::pick::PickId;
            use hephaestus::scene::SceneBuilder as _;
            let accent = doc.base_theme().palette.accent;
            let scene = renderer.scene();
            for rect in selection {
                scene.fill(
                    FillRule::NonZero,
                    Affine::IDENTITY,
                    &Brush::Solid(accent.with_alpha(0.3)),
                    None,
                    &rect.to_path(0.1),
                    PickId::Skip,
                );
            }
            if let Some(rect) = cursor {
                scene.fill(
                    FillRule::NonZero,
                    Affine::IDENTITY,
                    &Brush::Solid(accent),
                    None,
                    &rect.to_path(0.1),
                    PickId::Skip,
                );
            }
        }

        let mut header = FrameHeader {
            flags: self.encoding.flag() | if spec.draft { FLAG_DRAFT } else { 0 },
            status: FrameStatus::Ok,
            width,
            height,
            dpi,
            tab: tab.0,
            seq: spec.seq,
            payload_len: 0,
        };
        let bytes = (width as usize) * (height as usize) * 4;

        match self.encoding {
            Encoding::RawRgba => {
                // Header and pixels in one allocation, rasterized straight
                // into the tail of it, so the buffer that reaches the webview
                // is never copied or concatenated.
                let mut out = vec![0u8; HEADER_LEN + bytes];
                renderer.render_to_buffer(width, height, background, &mut out[HEADER_LEN..])?;
                header.payload_len = bytes as u32;
                header.write_into(&mut out);
                Ok(out)
            }
            Encoding::PngFast => {
                self.pixels.clear();
                self.pixels.resize(bytes, 0);
                renderer.render_to_buffer(width, height, background, &mut self.pixels)?;
                let png = encode_png(width, height, &self.pixels, PngCompression::Fast, Some(dpi))
                    .map_err(ViewerError::Encode)?;
                Ok(header.with_payload(&png))
            }
        }
    }

    /// Write a document out.
    fn export(
        &mut self,
        tab: TabId,
        spec: &export::ExportSpec,
        path: &std::path::Path,
    ) -> Result<export::ExportReport, ViewerError> {
        if !self.docs.iter().any(|doc| doc.id == tab) {
            return Err(ViewerError::NoSuchTab(tab.0));
        }
        // A vector export needs no adapter, so a failure to get one must not
        // stop it — hence asking only when the format is pixels.
        if spec.format.is_raster() {
            self.start_renderer()?;
        }
        let renderer = self.renderer.as_mut();
        let doc = self
            .docs
            .iter()
            .find(|doc| doc.id == tab)
            .expect("checked above");
        export::export(doc, renderer, spec, path)
    }

    /// Write every open document into one folder.
    ///
    /// Unlike [`Self::export`], a renderer that will not start is not a
    /// hard failure: one document failing — for that reason or any other —
    /// must not stop the rest, so the failure lands in the report against
    /// each raster export that needed it.
    fn export_all(
        &mut self,
        spec: &export::ExportSpec,
        dir: &std::path::Path,
    ) -> export::ExportAllReport {
        if spec.format.is_raster() {
            let _ = self.start_renderer();
        }
        export::export_all(&self.docs, self.renderer.as_mut(), spec, dir)
    }

    /// Render a document into the clipboard's per-format payloads.
    ///
    /// Unlike [`Self::export`], a missing adapter is not an error: the PNG
    /// flavor is best-effort, so a failure to start the renderer leaves it
    /// out of the payloads rather than failing the copy — Keynote and
    /// Illustrator take the PDF, which needs no GPU.
    fn copy_payloads(
        &mut self,
        tab: TabId,
        geometry: Option<crate::channel::ViewGeometry>,
    ) -> Result<export::ClipboardPayloads, ViewerError> {
        if !self.docs.iter().any(|doc| doc.id == tab) {
            return Err(ViewerError::NoSuchTab(tab.0));
        }
        let _ = self.start_renderer();
        let renderer = self.renderer.as_mut();
        let doc = self
            .docs
            .iter()
            .find(|doc| doc.id == tab)
            .expect("checked above");
        export::clipboard_payloads(doc, renderer, geometry)
    }

    /// Re-read a document from disk.
    ///
    /// A failure that looks like a half-written file is retried; anything else
    /// is reported and the previous composition stays on screen, so a broken
    /// save leaves a working plot rather than an empty tab.
    fn reload(&mut self, tab: TabId, attempt: u8) {
        let Some(index) = self.docs.iter().position(|doc| doc.id == tab) else {
            return;
        };
        let path = self.docs[index].path.clone();

        let bytes = match std::fs::read(&path) {
            // Mid-rename the path can be briefly absent, and mid-write it can
            // be briefly empty. Both come good on their own.
            Ok(bytes) if bytes.is_empty() => {
                self.retry_or_fail(tab, attempt, "the file is empty", true);
                return;
            }
            Ok(bytes) => bytes,
            Err(error) => {
                let message = ViewerError::io(&path, error).to_string();
                self.retry_or_fail(tab, attempt, &message, true);
                return;
            }
        };

        match self.docs[index].reload(bytes) {
            Ok(()) => {
                let info = tab_info(&self.docs[index]);
                let _ = self.app.emit(EVENT_RELOADED, info);
                // A reload discards any edits in flight, so the star goes.
                self.retitle(tab);
            }
            Err(error) => {
                let again = match &error {
                    ViewerError::Document { source, .. } => retryable(source),
                    _ => false,
                };
                let message = error.to_string();
                self.retry_or_fail(tab, attempt, &message, again);
            }
        }
    }

    /// Queue another attempt, or record the failure and say so.
    fn retry_or_fail(&mut self, tab: TabId, attempt: u8, message: &str, again: bool) {
        if again && watch::schedule_reload(&self.sender, tab, attempt) {
            return;
        }
        if let Some(doc) = self.docs.iter_mut().find(|doc| doc.id == tab) {
            doc.stale = Some(message.to_string());
        }
        let _ = self.app.emit(
            EVENT_RELOAD_FAILED,
            ReloadFailed {
                id: tab,
                message: message.to_string(),
            },
        );
    }

    /// Make sure there is a renderer, asking the adapter at most once.
    fn start_renderer(&mut self) -> Result<(), ViewerError> {
        if self.renderer.is_some() {
            return Ok(());
        }
        if let Some(message) = &self.renderer_error {
            return Err(ViewerError::Rejected(message.clone()));
        }
        match HybridRenderer::new() {
            Ok(renderer) => {
                self.renderer = Some(renderer);
                Ok(())
            }
            Err(error) => {
                let message = format!("cannot rasterize: {error}");
                self.renderer_error = Some(message.clone());
                Err(ViewerError::Rejected(message))
            }
        }
    }
}

/// Payload of [`EVENT_RELOAD_FAILED`].
#[derive(Debug, Clone, serde::Serialize)]
struct ReloadFailed {
    id: TabId,
    message: String,
}

/// What the frontend is told about a document.
fn tab_info(doc: &OpenDoc) -> TabInfo {
    TabInfo {
        id: doc.id,
        title: doc.title(),
        path: doc.path.display().to_string(),
        generation: doc.generation,
        hint_width: doc.hints.size.map(|(w, _)| w),
        hint_height: doc.hints.size.map(|(_, h)| h),
        hint_dpi: doc.hints.dpi,
        writer_version: doc.writer_version.clone(),
        stale: doc.stale.clone(),
    }
}

/// Turn a frame request into the size and resolution to solve at.
///
/// A draft halves both, which leaves the point-space extent — `px / dpi × 72`,
/// and the only thing the layout is solved against — the same to within half a
/// pixel. So a draft is the same picture at fewer samples rather than a
/// different one, and it costs a quarter of the pixels to send.
fn frame_geometry(spec: &FrameSpec) -> Result<(u32, u32, f64), ViewerError> {
    let (width, height, dpi) = if spec.draft {
        (
            spec.width.div_ceil(2),
            spec.height.div_ceil(2),
            spec.dpi / 2.0,
        )
    } else {
        (spec.width, spec.height, spec.dpi)
    };
    if !dpi.is_finite() || dpi <= 0.0 {
        return Err(ViewerError::Rejected(format!(
            "{} is not a usable resolution",
            spec.dpi
        )));
    }
    Ok((
        width.clamp(1, MAX_TEXTURE_DIMENSION),
        height.clamp(1, MAX_TEXTURE_DIMENSION),
        dpi,
    ))
}

/// The environment's theme registry: `AGALMA_THEME_PATH` plus the XDG
/// config folder, scanned on demand.
fn theme_registry() -> Result<hephaestus::plot::theme::ThemeRegistry, ViewerError> {
    ThemeSearchPath::from_environment()
        .scan()
        .map_err(|e| ViewerError::Rejected(format!("the theme folders could not be read: {e}")))
}

/// The built-in variant named `name`, spelled as its constructor.
fn builtin_theme(name: &str) -> Result<LoadedTheme, ViewerError> {
    let theme = match name {
        "default" => Theme::default(),
        "dark" => Theme::dark(),
        "minimal" => Theme::minimal(),
        "classic" => Theme::classic(),
        "bw" => Theme::bw(),
        "void" => Theme::void(),
        _ => {
            return Err(ViewerError::Rejected(format!(
                "unknown built-in theme `{name}`"
            )))
        }
    };
    Ok(LoadedTheme::Theme(theme))
}

/// Read an imported theme file. A file named `_brand.yml` — or one the
/// theme loader rejects but the brand parser accepts — becomes a
/// synthesized theme; anything else loads as theme YAML, resolving
/// `extends: "@name"` against the registry. The report strings are a
/// brand import's font-priming failures, empty for anything else.
fn load_import(path: &std::path::Path) -> Result<(LoadedTheme, Vec<String>), ViewerError> {
    if path.file_name().is_some_and(|n| n == "_brand.yml") {
        let (theme, warnings) = brand_theme(path)?;
        return Ok((LoadedTheme::Theme(theme), warnings));
    }
    let registry = theme_registry()?;
    let resolver = registry.resolver();
    match ThemeLoader::file(path).resolver(&resolver).load() {
        Ok((loaded, _)) => Ok((loaded, Vec::new())),
        Err(error) => match brand_theme(path) {
            Ok((theme, warnings)) => Ok((LoadedTheme::Theme(theme), warnings)),
            Err(_) => Err(ViewerError::Rejected(format!(
                "{}: {error}",
                path.display()
            ))),
        },
    }
}

/// Synthesize a theme from a `_brand.yml` document: the light mapping
/// always — dark mode is a display mode, and the installed base is the
/// un-inverted theme. The brand's `typography.fonts` declarations are
/// primed into the font collection; the report strings say what did
/// not resolve, for the sidebar to show.
fn brand_theme(path: &std::path::Path) -> Result<(Theme, Vec<String>), ViewerError> {
    let brand = agalma::brand::Brand::from_yaml_file(path)
        .map_err(|e| ViewerError::Rejected(format!("{}: {e}", path.display())))?;
    let warnings = prime_brand_fonts(&brand, path);
    Ok((brand.theme(), warnings))
}

/// Register the fonts a brand declares. Google and Bunny sources are
/// fetched (cached on disk across runs); a `file` source's local paths
/// read relative to the brand file; a URL file entry is reported
/// rather than fetched. A system family needs nothing. Every failure
/// degrades to a report line — a font that doesn't resolve renders
/// with the fallback chain, which is still a working plot.
fn prime_brand_fonts(brand: &agalma::brand::Brand, path: &std::path::Path) -> Vec<String> {
    use agalma::brand::BrandFontSource;
    let mut warnings = Vec::new();
    for font in &brand.fonts {
        let family = &font.family;
        match font.source {
            BrandFontSource::Google => {
                if let Err(e) = hephaestus::text::fetch_google_font(family) {
                    warnings.push(format!("{family}: {e}"));
                }
            }
            BrandFontSource::Bunny => {
                if let Err(e) = hephaestus::text::fetch_bunny_font(family) {
                    warnings.push(format!("{family}: {e}"));
                }
            }
            BrandFontSource::File => {
                let dir = path.parent().map(std::path::Path::to_path_buf);
                for file in &font.files {
                    if file.path.starts_with("http://") || file.path.starts_with("https://") {
                        warnings.push(format!("{family}: {} is a URL, not fetched", file.path));
                        continue;
                    }
                    let local = dir.as_ref().map(|d| d.join(&file.path)).unwrap_or_default();
                    match hephaestus::text::register_font_path(&local) {
                        Ok(0) | Err(_) => {
                            warnings
                                .push(format!("{family}: {} did not register", local.display()));
                        }
                        Ok(_) => {}
                    }
                }
            }
            BrandFontSource::System | BrandFontSource::Unspecified => {}
        }
    }
    warnings
}
