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
use std::panic::{catch_unwind, AssertUnwindSafe};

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

/// The largest file [`read_capped`] reads as a document when opening or
/// reloading one. A plot document is configuration plus whatever images it
/// embeds; a file past this is not one, and reading it whole would only find
/// that out after allocating all of it.
pub const MAX_DOCUMENT_BYTES: u64 = 256 * 1024 * 1024;

/// The most pixels one frame may have: 64 Mpx, or 256 MiB of RGBA. Each side
/// is already clamped to the texture limit, which on its own still admits a
/// 1 GiB frame; this is several times an 8K display's worth.
pub const MAX_FRAME_PIXELS: u64 = 64 * 1024 * 1024;

/// What the render thread needs from the app around it.
///
/// Behind a trait so the thread can run without a Tauri app at all — which is
/// how `tests/render_thread.rs` drives real requests through it headlessly.
pub trait Host: Send + 'static {
    /// Send `payload` to every window as `event`.
    fn emit<S: serde::Serialize + Clone>(&self, event: &str, payload: S);

    /// Show a document's title and dirty state in whichever window shows it,
    /// and mirror the dirty state for the close-confirm (see
    /// [`crate::windows::DirtyTabs`]). Called for documents no window shows,
    /// too.
    fn retitle(&self, tab: TabId, title: &str, dirty: bool);

    /// Forget a document the render thread has closed on its own, so nothing
    /// keeps asking about it: its dirty mirror goes, and its window is left
    /// showing nothing.
    fn forget(&self, tab: TabId);
}

impl<R: tauri::Runtime> Host for AppHandle<R> {
    fn emit<S: serde::Serialize + Clone>(&self, event: &str, payload: S) {
        let _ = Emitter::emit(self, event, payload);
    }

    fn retitle(&self, tab: TabId, title: &str, dirty: bool) {
        // The close-confirm reads its copy on the main thread, and needs it
        // even while no window is showing the document — see DirtyTabs.
        if let Some(tabs) = self.try_state::<crate::windows::DirtyTabs>() {
            tabs.set(tab, dirty);
        }
        let Some(label) = crate::windows::label_showing(self, tab) else {
            return;
        };
        if let Some(window) = self.get_webview_window(&label) {
            let _ = window.set_title(&if dirty {
                format!("{title} *")
            } else {
                title.to_string()
            });
        }
    }

    fn forget(&self, tab: TabId) {
        if let Some(tabs) = self.try_state::<crate::windows::DirtyTabs>() {
            tabs.forget(tab);
        }
        // The window stays, showing its last frame and the banner, but as an
        // empty window: File ▸ Open from it fills it again, and a re-open of
        // the same file is not pointed at a binding to nothing.
        if let Some(map) = self.try_state::<crate::windows::WindowMap>() {
            map.unbind(tab);
        }
    }
}

/// Start the render thread and return the handle to its inbox.
pub fn spawn(app: AppHandle) -> mpsc::Sender<Request> {
    spawn_with(app).0
}

/// Start the render thread against any [`Host`], returning its inbox and the
/// thread itself, which ends after [`Request::Shutdown`] or once every sender
/// is gone.
pub fn spawn_with<H: Host>(host: H) -> (mpsc::Sender<Request>, std::thread::JoinHandle<()>) {
    let (sender, receiver) = mpsc::channel();
    let own_sender = sender.clone();
    let thread = std::thread::Builder::new()
        .name("hephaestus-render".into())
        // Reading a document deserializes the theme tree, whose serde
        // recursion overflows a default 2 MiB stack in debug builds —
        // the same depth the test suite's big_stack helper allows for.
        // One thread, and the pages commit lazily.
        .stack_size(32 * 1024 * 1024)
        .spawn(move || run(receiver, own_sender, host))
        .expect("the render thread is the app; there is nothing to run without it");
    (sender, thread)
}

/// The thread body: take a request, take everything else already queued behind
/// it, and work through the batch.
fn run<H: Host>(receiver: mpsc::Receiver<Request>, sender: mpsc::Sender<Request>, host: H) {
    let mut worker = Worker::new(host, sender);
    while let Ok(first) = receiver.recv() {
        let mut batch = vec![first];
        batch.extend(receiver.try_iter());
        if worker.dispatch(batch) {
            break;
        }
    }
}

/// Everything the render thread owns.
struct Worker<H: Host> {
    host: H,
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

impl<H: Host> Worker<H> {
    fn new(host: H, sender: mpsc::Sender<Request>) -> Self {
        Self {
            host,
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
    ///
    /// Each request runs behind `catch_unwind`. A panic would otherwise end
    /// this thread and with it every open document; caught, it costs the one
    /// document the request was about (see [`Self::recover`]), and its reply
    /// is dropped, which the caller sees as [`ViewerError::Dropped`].
    fn dispatch(&mut self, batch: Vec<Request>) -> bool {
        let mut newest: HashMap<TabId, usize> = HashMap::new();
        for (index, request) in batch.iter().enumerate() {
            if let Request::Frame { tab, .. } = request {
                newest.insert(*tab, index);
            }
        }

        for (index, request) in batch.into_iter().enumerate() {
            let superseded = matches!(
                &request,
                Request::Frame { tab, .. } if newest.get(tab) != Some(&index)
            );
            let target = target_of(&request);
            match catch_unwind(AssertUnwindSafe(|| self.handle(request, superseded))) {
                Ok(true) => return true,
                Ok(false) => {}
                Err(payload) => self.recover(target, &panic_message(payload.as_ref())),
            }
        }
        false
    }

    /// Answer one request. Returns whether to stop.
    fn handle(&mut self, request: Request, superseded: bool) -> bool {
        match request {
            Request::Frame { tab, spec, reply } => {
                let bytes = if superseded {
                    FrameHeader::empty(FrameStatus::Superseded, tab.0, spec.seq).with_payload(&[])
                } else {
                    self.frame(tab, spec)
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
            Request::Interact { tab, event, reply } => {
                let result = self
                    .docs
                    .iter_mut()
                    .find(|doc| doc.id == tab)
                    .ok_or(ViewerError::NoSuchTab(tab.0))
                    .map(|doc| doc.interact(&event));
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
                    .map(|doc| {
                        let was_dirty = doc.dirty;
                        (doc.session_op(op), was_dirty != doc.dirty)
                    });
                // A keystroke writes through to the labels; the star and the
                // close-confirm's mirror follow it here rather than waiting
                // on the frontend. Only on a change: this runs per keystroke.
                let result = result.map(|(answer, changed)| {
                    if changed {
                        self.retitle(tab);
                    }
                    answer
                });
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
                if result.is_ok() {
                    self.retitle(tab);
                }
                let _ = reply.send(result);
            }
            Request::Save { tab, reply } => {
                let result = match self.docs.iter_mut().find(|doc| doc.id == tab) {
                    // The file now holds what is on screen, so whatever a
                    // reload had to say about it — a held change, a broken
                    // write — no longer describes it.
                    Some(doc) => doc.save().inspect(|()| doc.stale = None),
                    None => Err(ViewerError::NoSuchTab(tab.0)),
                };
                if result.is_ok() {
                    self.retitle(tab);
                }
                let _ = reply.send(result);
            }
            Request::Shutdown => return true,
        }
        false
    }

    /// Clean up after a request that panicked.
    ///
    /// The document it was about is closed rather than kept: the panic may
    /// have left it half-mutated, and drawing or saving a composition in that
    /// state is worse than losing it. Its window keeps its last frame —
    /// frames for the closed tab answer [`FrameStatus::NoSuchTab`], which the
    /// frontend ignores — and gets the banner a failed reload gets, saying
    /// why. The renderer is dropped too, since a panic mid-frame can leave it
    /// half-encoded; the next frame builds a fresh one.
    fn recover(&mut self, target: Option<TabId>, message: &str) {
        eprintln!("hephaestus-viewer: a request panicked on the render thread: {message}");
        self.renderer = None;
        let Some(tab) = target else {
            return;
        };
        if !self.docs.iter().any(|doc| doc.id == tab) {
            return;
        }
        // Closing touches only the document list and the watch, neither of
        // which the request could have left inconsistent; a second panic here
        // would end the thread, which is the outcome being avoided.
        let _ = catch_unwind(AssertUnwindSafe(|| self.close(tab)));
        self.docs.retain(|doc| doc.id != tab);
        self.host.forget(tab);
        self.host.emit(
            EVENT_RELOAD_FAILED,
            ReloadFailed {
                id: tab,
                message: ViewerError::Panicked(message.to_string()).to_string()
                    + ". Reopen the file to continue.",
            },
        );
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

            let result = read_capped(&path, MAX_DOCUMENT_BYTES).and_then(|bytes| {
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
            return match doc.try_restore_doc_theme()? {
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
                doc.try_install_base_theme(theme, origin)?;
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
                self.host.emit(EVENT_THEME_APPLIED, tab_info(doc));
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
        self.host.retitle(tab, &doc.title(), doc.dirty);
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
        // An open label session shapes its label's run for editing;
        // every other draw leaves the plain layout in place. Cheap on
        // every frame: a no-op unless the mode changed.
        session::sync_label_editing(doc.session.as_ref(), &mut doc.comp);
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
                fit_scratch(&mut self.pixels, bytes);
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
    ///
    /// Whether the read bytes replace the document at all is
    /// [`reload_gate`]'s call: bytes the document already holds — its own
    /// save, landing in the watched directory — are not a change, and a
    /// document with unsaved edits is never replaced behind the user's back.
    fn reload(&mut self, tab: TabId, attempt: u8) {
        let Some(index) = self.docs.iter().position(|doc| doc.id == tab) else {
            return;
        };
        let path = self.docs[index].path.clone();

        let bytes = match read_capped(&path, MAX_DOCUMENT_BYTES) {
            // Mid-write the file can be briefly empty, which comes good on
            // its own.
            Ok(bytes) if bytes.is_empty() => {
                self.retry_or_fail(tab, attempt, "the file is empty", true);
                return;
            }
            Ok(bytes) => bytes,
            // Gone: renamed away, moved to the trash, or deleted by a writer
            // about to create it again. The plot on screen is still worth
            // showing and exporting, so there is nothing to retry or report;
            // a file that does reappear arrives as a creation and reloads
            // then.
            Err(error) if error.is_not_found() => return,
            Err(error) => {
                let again = !matches!(error, ViewerError::TooLarge { .. });
                self.retry_or_fail(tab, attempt, &error.to_string(), again);
                return;
            }
        };

        let doc = &self.docs[index];
        match reload_gate(&doc.bytes, &bytes, doc.dirty, doc.stale.is_some()) {
            ReloadGate::Unchanged => return,
            ReloadGate::Hold => {
                let message = HELD_RELOAD.to_string();
                self.docs[index].stale = Some(message.clone());
                self.host
                    .emit(EVENT_RELOAD_FAILED, ReloadFailed { id: tab, message });
                return;
            }
            ReloadGate::Reload => {}
        }

        match self.docs[index].reload(bytes) {
            Ok(()) => {
                let info = tab_info(&self.docs[index]);
                self.host.emit(EVENT_RELOADED, info);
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
        self.host.emit(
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

/// The banner a document with unsaved edits gets when its file changes on
/// disk. Shown after the frontend's "could not be reloaded" line.
const HELD_RELOAD: &str = "The file changed on disk, and this window has unsaved edits — \
     they were kept. Save to overwrite the file with them, or close without \
     saving and reopen it to see the new version.";

/// What a reload should do with the bytes it read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReloadGate {
    /// Replace the document with what was read.
    Reload,
    /// Nothing changed: the bytes are the ones the document already holds.
    Unchanged,
    /// The file changed, but the document has unsaved edits. Keep it on
    /// screen and say so rather than discard them.
    Hold,
}

/// Decide what a reload does with `disk`, read for a document holding
/// `current` and in the given dirty and stale states.
///
/// Byte equality comes first, and is what keeps a save from reloading the
/// document it just wrote: the save lands in the watched directory, so every
/// one comes back as a change event. A stale document is the exception — its
/// banner describes a failed read, and identical bytes on a clean document
/// re-read cleanly and clear it.
pub fn reload_gate(current: &[u8], disk: &[u8], dirty: bool, stale: bool) -> ReloadGate {
    if current == disk && (dirty || !stale) {
        ReloadGate::Unchanged
    } else if dirty {
        ReloadGate::Hold
    } else {
        ReloadGate::Reload
    }
}

/// Read the file at `path`, refusing one larger than `limit` bytes before
/// reading past it.
pub fn read_capped(path: &std::path::Path, limit: u64) -> Result<Vec<u8>, ViewerError> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).map_err(|error| ViewerError::io(path, error))?;
    let expected = file.metadata().map(|meta| meta.len()).unwrap_or(0);
    let too_large = || ViewerError::TooLarge {
        path: path.display().to_string(),
        limit,
    };
    if expected > limit {
        return Err(too_large());
    }
    // `take` past the limit by one, so a file that grew after the size check
    // is still caught without being read whole.
    let mut bytes = Vec::with_capacity(expected as usize);
    file.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| ViewerError::io(path, error))?;
    if bytes.len() as u64 > limit {
        return Err(too_large());
    }
    Ok(bytes)
}

/// Size the reused pixel buffer for a `bytes`-long frame, giving memory back
/// once it is far larger than what is being drawn — one huge frame must not
/// pin its allocation for the life of the process. The slack is wide enough
/// that a resize drag alternating draft and crisp frames, a 4× swing, never
/// reallocates.
fn fit_scratch(buffer: &mut Vec<u8>, bytes: usize) {
    const SLACK: usize = 8;
    const FLOOR: usize = 64 * 1024 * 1024;
    buffer.clear();
    if buffer.capacity() > FLOOR && buffer.capacity() / SLACK > bytes {
        buffer.shrink_to(bytes);
    }
    buffer.resize(bytes, 0);
}

/// The document a request is about, which is the one a panic while answering
/// it costs.
fn target_of(request: &Request) -> Option<TabId> {
    match request {
        Request::Close { tab }
        | Request::Frame { tab, .. }
        | Request::Export { tab, .. }
        | Request::CopyPayloads { tab, .. }
        | Request::Reload { tab, .. }
        | Request::GetTheme { tab, .. }
        | Request::GetLabels { tab, .. }
        | Request::SetLabels { tab, .. }
        | Request::SetTheme { tab, .. }
        | Request::ApplyTheme { tab, .. }
        | Request::ApplyThemeToAll { tab, .. }
        | Request::RevertToOriginal { tab, .. }
        | Request::RemoveThemePart { tab, .. }
        | Request::GetThemeInfo { tab, .. }
        | Request::ExportTheme { tab, .. }
        | Request::GetAdjustmentsYaml { tab, .. }
        | Request::ApplyAdjustmentsYaml { tab, .. }
        | Request::PickTheme { tab, .. }
        | Request::Interact { tab, .. }
        | Request::ListScopes { tab, .. }
        | Request::ScopeRect { tab, .. }
        | Request::LabelSlots { tab, .. }
        | Request::LabelEditBegin { tab, .. }
        | Request::LabelEditOp { tab, .. }
        | Request::LabelEditEnd { tab, .. }
        | Request::Save { tab, .. } => Some(*tab),
        Request::Attach { tab, .. } => *tab,
        // App-scoped: a panic here costs the reply, not a document.
        Request::Open { .. }
        | Request::SetDark { .. }
        | Request::ExportAll { .. }
        | Request::Shutdown => None,
    }
}

/// The text a panic was raised with, when it carried any.
fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a panic with no message".to_string())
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
///
/// A side of zero is refused rather than drawn as one pixel: the frontend
/// never asks for one, so a request that does is not describing a window. A
/// side past [`MAX_TEXTURE_DIMENSION`] is clamped to it, and a frame past
/// [`MAX_FRAME_PIXELS`] in total is refused.
pub fn frame_geometry(spec: &FrameSpec) -> Result<(u32, u32, f64), ViewerError> {
    if spec.width == 0 || spec.height == 0 {
        return Err(ViewerError::Rejected(format!(
            "a {}×{} frame has no pixels to draw",
            spec.width, spec.height
        )));
    }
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
    let (width, height) = (
        width.min(MAX_TEXTURE_DIMENSION),
        height.min(MAX_TEXTURE_DIMENSION),
    );
    if u64::from(width) * u64::from(height) > MAX_FRAME_PIXELS {
        return Err(ViewerError::Rejected(format!(
            "a {width}×{height} frame is past the {} Mpx a frame may have",
            MAX_FRAME_PIXELS / (1024 * 1024)
        )));
    }
    Ok((width, height, dpi))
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

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{mpsc, Arc, Mutex};

    use hephaestus::document::{read_document, write_composition, ReadContext, WriteOptions};

    use super::*;

    const FIXTURE: &[u8] = include_bytes!("../../tests/fixtures/document.hep");

    /// Everything the worker told the app.
    #[derive(Clone, Default)]
    struct Recorder {
        /// Events by name, tab id and message (empty when there is none).
        events: Arc<Mutex<Vec<(String, u32, String)>>>,
        forgotten: Arc<Mutex<Vec<TabId>>>,
        /// A tab whose next retitle panics, or 0 for none.
        panic_on_retitle: Arc<AtomicU32>,
    }

    impl Host for Recorder {
        fn emit<S: serde::Serialize + Clone>(&self, event: &str, payload: S) {
            let payload = serde_json::to_value(payload).unwrap();
            let id = payload["id"].as_u64().unwrap_or(0) as u32;
            let message = payload["message"].as_str().unwrap_or("").to_string();
            self.events
                .lock()
                .unwrap()
                .push((event.to_string(), id, message));
        }
        fn retitle(&self, tab: TabId, _: &str, _: bool) {
            if self.panic_on_retitle.swap(0, Ordering::SeqCst) == tab.0 && tab.0 != 0 {
                panic!("injected panic while retitling tab {tab}");
            }
        }
        fn forget(&self, tab: TabId) {
            self.forgotten.lock().unwrap().push(tab);
        }
    }

    impl Recorder {
        fn count(&self, event: &str, tab: TabId) -> usize {
            let events = self.events.lock().unwrap();
            events
                .iter()
                .filter(|(name, id, _)| name == event && *id == tab.0)
                .count()
        }

        fn last_message(&self, event: &str, tab: TabId) -> Option<String> {
            let events = self.events.lock().unwrap();
            events
                .iter()
                .rev()
                .find(|(name, id, _)| name == event && *id == tab.0)
                .map(|(_, _, message)| message.clone())
        }
    }

    /// Run one request through the worker the way the thread does, and wait
    /// for its answer.
    fn ask<T>(
        worker: &mut Worker<Recorder>,
        make: impl FnOnce(crate::channel::Reply<T>) -> Request,
    ) -> Result<T, ViewerError> {
        let (reply, answer) = tokio::sync::oneshot::channel();
        worker.dispatch(vec![make(reply)]);
        answer.blocking_recv().map_err(|_| ViewerError::Dropped)?
    }

    fn doc(worker: &Worker<Recorder>, tab: TabId) -> &OpenDoc {
        worker.docs.iter().find(|doc| doc.id == tab).unwrap()
    }

    /// Give `tab` an unsaved edit with provenance: a picker base.
    fn edit(worker: &mut Worker<Recorder>, tab: TabId) {
        use crate::channel::ThemeSelection;
        ask(worker, |reply| Request::ApplyTheme {
            tab,
            selection: ThemeSelection::Builtin("dark"),
            scope: None,
            reply,
        })
        .unwrap();
        assert!(doc(worker, tab).dirty);
    }

    /// Run `body` against a fresh worker and scratch folder, on a stack deep
    /// enough to decode a document's theme tree in a debug build.
    fn with_worker(tag: &str, body: impl FnOnce(&mut Worker<Recorder>, &Path) + Send + 'static) {
        let dir =
            std::env::temp_dir().join(format!("hephaestus-worker-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let scratch = dir.clone();
        let outcome = std::thread::Builder::new()
            .stack_size(32 * 1024 * 1024)
            .spawn(move || {
                // The receiver is kept alive so a queued retry has somewhere
                // to land, and never read, so none runs.
                let (sender, _inbox) = mpsc::channel();
                let mut worker = Worker::new(Recorder::default(), sender);
                body(&mut worker, &scratch);
            })
            .unwrap()
            .join();
        let _ = std::fs::remove_dir_all(&dir);
        outcome.unwrap();
    }

    fn open(worker: &mut Worker<Recorder>, path: PathBuf) -> TabId {
        let outcome = worker.open(vec![path]);
        assert!(outcome.failed.is_empty());
        outcome.opened[0].id
    }

    fn info(worker: &Worker<Recorder>, tab: TabId) -> TabInfo {
        tab_info(worker.docs.iter().find(|doc| doc.id == tab).unwrap())
    }

    /// The fixture written out again with a different size hint.
    fn changed_fixture() -> Vec<u8> {
        let read = read_document(FIXTURE, ReadContext::builtin()).unwrap();
        write_composition(
            &read.composition,
            &WriteOptions::new().size_hint(1234.0, 567.0),
        )
        .unwrap()
    }

    #[test]
    fn a_save_does_not_reload_the_document_it_wrote() {
        with_worker("self-save", |worker, dir| {
            let path = dir.join("saved.hep");
            std::fs::write(&path, FIXTURE).unwrap();
            let tab = open(worker, path.clone());

            edit(worker, tab);
            ask(worker, |reply| Request::Save { tab, reply }).unwrap();
            // The save's own write, arriving as the watcher reports it.
            worker.reload(tab, 0);

            assert_eq!(worker.host.count(EVENT_RELOADED, tab), 0);
            let doc = doc(worker, tab);
            assert_eq!(doc.generation, 0, "nothing was re-read");
            assert!(!doc.dirty);
            assert!(
                doc.theme_info_json()["base"].is_string(),
                "the picker provenance survives its own save"
            );
            assert!(
                std::fs::read_dir(dir).unwrap().count() == 1,
                "the save leaves no temporary behind"
            );
        });
    }

    #[test]
    fn an_external_change_does_not_clobber_unsaved_edits() {
        with_worker("dirty", |worker, dir| {
            let path = dir.join("dirty.hep");
            std::fs::write(&path, FIXTURE).unwrap();
            let tab = open(worker, path.clone());

            edit(worker, tab);
            std::fs::write(&path, changed_fixture()).unwrap();
            worker.reload(tab, 0);

            assert_eq!(worker.host.count(EVENT_RELOADED, tab), 0);
            let held = doc(worker, tab);
            assert_eq!(held.generation, 0, "the edited document stays on screen");
            assert!(held.dirty && held.theme_info_json()["base"].is_string());
            let stale = held.stale.clone().expect("the tab is marked");
            assert!(stale.contains("unsaved edits"), "{stale}");
            assert_eq!(
                worker.host.last_message(EVENT_RELOAD_FAILED, tab),
                Some(stale)
            );

            // A second event for the same change banners again rather than
            // reloading.
            worker.reload(tab, 0);
            assert_eq!(doc(worker, tab).generation, 0);

            // Saving writes the edits over the change, and the mark goes.
            ask(worker, |reply| Request::Save { tab, reply }).unwrap();
            assert_eq!(doc(worker, tab).stale, None);
        });
    }

    #[test]
    fn a_panic_costs_one_document_and_not_the_thread() {
        with_worker("panic", |worker, dir| {
            for name in ["victim.hep", "survivor.hep"] {
                std::fs::write(dir.join(name), FIXTURE).unwrap();
            }
            let victim = open(worker, dir.join("victim.hep"));
            let survivor = open(worker, dir.join("survivor.hep"));

            // A theme install retitles its document; this one panics there.
            worker
                .host
                .panic_on_retitle
                .store(victim.0, Ordering::SeqCst);
            let answer = ask(worker, |reply| Request::ApplyTheme {
                tab: victim,
                selection: crate::channel::ThemeSelection::Builtin("dark"),
                scope: None,
                reply,
            });
            assert!(matches!(answer, Err(ViewerError::Dropped)), "{answer:?}");

            // The victim is gone, forgotten and its window told why…
            assert!(worker.docs.iter().all(|doc| doc.id != victim));
            assert!(worker.host.forgotten.lock().unwrap().contains(&victim));
            let message = worker
                .host
                .last_message(EVENT_RELOAD_FAILED, victim)
                .expect("the victim's window is told");
            assert!(message.contains("injected panic"), "{message}");
            // …and anything later asking about it finds no document.
            let gone = ask(worker, |reply| Request::Save { tab: victim, reply });
            assert!(matches!(gone, Err(ViewerError::NoSuchTab(_))), "{gone:?}");

            // The survivor is untouched and still edits and saves.
            edit(worker, survivor);
            ask(worker, |reply| Request::Save {
                tab: survivor,
                reply,
            })
            .unwrap();

            // The file that was open can be opened again afresh.
            let reopened = open(worker, dir.join("victim.hep"));
            assert_ne!(reopened, victim);
        });
    }

    #[test]
    fn an_external_change_to_a_clean_document_reloads() {
        with_worker("clean", |worker, dir| {
            let path = dir.join("clean.hep");
            std::fs::write(&path, FIXTURE).unwrap();
            let tab = open(worker, path.clone());

            std::fs::write(&path, changed_fixture()).unwrap();
            worker.reload(tab, 0);

            let info = info(worker, tab);
            assert_eq!(worker.host.count(EVENT_RELOADED, tab), 1);
            assert_eq!(info.generation, 1);
            assert_eq!(info.hint_width, Some(1234.0));
            assert_eq!(info.stale, None);
        });
    }

    #[test]
    fn a_removed_file_keeps_its_plot_without_a_banner() {
        with_worker("removed", |worker, dir| {
            let path = dir.join("removed.hep");
            std::fs::write(&path, FIXTURE).unwrap();
            let tab = open(worker, path.clone());

            std::fs::remove_file(&path).unwrap();
            worker.reload(tab, 0);

            let info = info(worker, tab);
            assert_eq!(info.generation, 0);
            assert_eq!(info.stale, None);
            assert_eq!(worker.host.count(EVENT_RELOAD_FAILED, tab), 0);

            // A file that comes back is a change like any other.
            std::fs::write(&path, changed_fixture()).unwrap();
            worker.reload(tab, 0);
            assert_eq!(worker.host.count(EVENT_RELOADED, tab), 1);
        });
    }

    #[test]
    fn a_frame_with_no_pixels_is_refused() {
        let spec = |width, height, draft| FrameSpec {
            width,
            height,
            dpi: 96.0,
            draft,
            seq: 1,
        };
        assert!(frame_geometry(&spec(0, 600, false)).is_err());
        assert!(frame_geometry(&spec(800, 0, true)).is_err());
        assert_eq!(frame_geometry(&spec(1, 1, true)).unwrap().0, 1);
        let side = MAX_TEXTURE_DIMENSION;
        assert_eq!(frame_geometry(&spec(side + 1, 8, false)).unwrap().0, side);
    }

    #[test]
    fn the_scratch_buffer_gives_back_an_oversized_frame() {
        let mut pixels = Vec::new();
        fit_scratch(&mut pixels, 200 * 1024 * 1024);
        fit_scratch(&mut pixels, 1024);
        assert_eq!(pixels.len(), 1024);
        assert!(pixels.capacity() < 64 * 1024 * 1024);
    }
}
