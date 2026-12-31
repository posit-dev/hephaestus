//! The one seam between Tauri's threads and the thread that owns the
//! documents.
//!
//! Everything a command wants done happens on the render thread, so a command
//! is a message plus a place to put the answer. That shape is forced rather
//! than chosen: a [`PlotComposition`](hephaestus::plot::PlotComposition) is
//! neither `Send` nor `Sync`, so it can live in no shared state and be moved
//! to no other thread once built. What crosses the boundary is a request and a
//! reply, and [`assert_send`] is what keeps it that way.

use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::Mutex;

use tokio::sync::oneshot;

use crate::error::ViewerError;
use crate::render::export::{ClipboardPayloads, ExportAllReport, ExportReport, ExportSpec};

/// Where a document's base theme came from, for the YAML export's
/// `extends` spelling. Recorded when a base is installed from the theme
/// picker or an import; a theme the document itself carried has no
/// provenance, so only the standalone and part exports apply to it.
#[derive(Debug, Clone)]
pub enum BaseOrigin {
    /// A built-in variant, named the way `extends` resolves it (`bw`, …).
    Builtin(&'static str),
    /// A registry theme, named with the sigil `extends: "@name"` wants.
    Registry(String),
    /// A theme synthesized from a `_brand.yml` import: a layer over
    /// `Theme::default`, so the diff names `default` as its base.
    Brand,
    /// A theme YAML file, named by its path — meaningful only where the
    /// file still lives, which is the common case for an exported overlay
    /// that stays beside what it styles.
    File(PathBuf),
}

impl BaseOrigin {
    /// The `extends` value the loader resolves back to this base.
    pub fn extends(&self) -> String {
        match self {
            Self::Builtin(name) => (*name).to_string(),
            Self::Registry(name) => format!("@{name}"),
            Self::Brand => "default".to_string(),
            Self::File(path) => path.display().to_string(),
        }
    }

    /// The picker's label for this base: a name for everything but a
    /// file, which displays its path.
    pub fn label(&self) -> String {
        match self {
            Self::Builtin(name) => (*name).to_string(),
            Self::Registry(name) => name.clone(),
            Self::Brand => "_brand.yml".to_string(),
            Self::File(path) => path.display().to_string(),
        }
    }
}

/// What a picker selection or an import names, before anything is
/// loaded. The load happens on the render thread — a `Theme` is 46 KB
/// by value, and constructing or moving one on a tokio worker's 2 MiB
/// stack overflows it in a debug build, so a command forwards the
/// *name* and only the render thread ever holds the theme.
#[derive(Debug, Clone)]
pub enum ThemeSelection {
    /// A built-in variant, by name (`default`, `dark`, `minimal`,
    /// `classic`, `bw`, `void`).
    Builtin(&'static str),
    /// A registry theme, by its `name:` key.
    Registry(String),
    /// A file picked in the import dialog — theme YAML, or a
    /// `_brand.yml` to synthesize from.
    ImportFile(PathBuf),
    /// The theme the document itself came with, kept aside when a
    /// picker or import selection first replaced it.
    Document,
}

/// The metadata keys a theme YAML export carries (`name`,
/// `description`, `version`), as the frontend's export dialog collects
/// them. A blank field is `None` and omitted from the document.
#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct ThemeMeta {
    /// The document's display name — the key a registry indexes by.
    pub name: Option<String>,
    /// A free-text description.
    pub description: Option<String>,
    /// A version tag, held as a string.
    pub version: Option<String>,
}

/// Which shape [`Request::ExportTheme`] writes: a self-contained
/// document, a sparse overlay carrying `extends`, or the same
/// difference as a part document naming no base.
#[derive(Debug, Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeExportMode {
    /// Every slot spelled out, sealed `complete: true`.
    Standalone,
    /// Only what differs from the base, opening with `extends`. Needs a
    /// base with provenance, since the document has to name it.
    Diff,
    /// The same difference, as a theme part with no `extends`. Naming
    /// no base, it needs no provenance either: the anchor is the
    /// document's own theme when no picker base is installed.
    Part,
}

/// A failure to apply the adjustments YAML, shaped for the editor that
/// sent it: the message, plus the 1-based line and column when the
/// parser located the problem in the text itself.
#[derive(Debug, Clone, serde::Serialize)]
pub struct AdjustmentsError {
    /// What went wrong, including the theme key path when the document
    /// parsed but a value did not fit its slot.
    pub message: String,
    /// The 1-based line the parser pointed at, when it pointed.
    pub line: Option<usize>,
    /// The 1-based column the parser pointed at, when it pointed.
    pub column: Option<usize>,
}

impl AdjustmentsError {
    /// A plain rejection with no text location.
    pub fn message(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            line: None,
            column: None,
        }
    }
}

/// Identity of one open document, as the frontend refers to it.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(transparent)]
pub struct TabId(pub u32);

impl std::fmt::Display for TabId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// Where a request's answer goes.
pub type Reply<T> = oneshot::Sender<Result<T, ViewerError>>;

/// What the frontend knows about one open document.
#[derive(Debug, Clone, serde::Serialize)]
pub struct TabInfo {
    /// Identity to pass back for a frame, an export or a close.
    pub id: TabId,
    /// File name, for the tab strip.
    pub title: String,
    /// Full path, for the tooltip and for recognizing a re-open.
    pub path: String,
    /// Bumped on each successful reload.
    pub generation: u32,
    /// Width in points the writer rendered at, if it recorded one. Advisory,
    /// and useful as an aspect ratio before anything is laid out.
    pub hint_width: Option<f64>,
    /// Height in points the writer rendered at, if it recorded one.
    pub hint_height: Option<f64>,
    /// Resolution the writer rendered at, if it recorded one.
    pub hint_dpi: Option<f64>,
    /// Version of whatever wrote the document.
    pub writer_version: Option<String>,
    /// Why the last reload failed, when it did. The document on screen is the
    /// last one that read cleanly.
    pub stale: Option<String>,
}

/// What a window is told as it boots.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Attachment {
    /// The document this window shows, or `None` if it shows none.
    pub document: Option<TabInfo>,
    /// Whether the inverted theme is in use.
    ///
    /// A window-wide preference, so a second window adopts it rather than
    /// deciding again from the desktop's setting and broadcasting a change
    /// every other window would have to redraw for.
    pub dark: bool,
}

/// The result of asking for one or more files to be opened.
///
/// Partial success is the normal case worth designing for: dropping four files
/// on the window where one is truncated should open three and say so about the
/// fourth.
#[derive(Debug, Clone, serde::Serialize)]
pub struct OpenOutcome {
    /// Documents now open. A file that was already open appears here as the
    /// tab it already had.
    pub opened: Vec<TabInfo>,
    /// Files that could not be opened, and why.
    pub failed: Vec<OpenFailure>,
}

/// One file that could not be opened.
#[derive(Debug, Clone, serde::Serialize)]
pub struct OpenFailure {
    /// The path as given.
    pub path: String,
    /// Text to show.
    pub message: String,
}

/// What the frontend wants drawn.
#[derive(Debug, Clone, Copy, serde::Deserialize)]
pub struct FrameSpec {
    /// Device pixels across.
    pub width: u32,
    /// Device pixels down.
    pub height: u32,
    /// `96 × devicePixelRatio`, which is what makes a theme length in points
    /// come out the right physical size.
    pub dpi: f64,
    /// Render at half resolution.
    ///
    /// Halving the size and the dpi together leaves the point-space extent
    /// unchanged, so the layout solves the same way — the same ticks, the same
    /// line breaks — at a quarter of the pixels. That makes it a cheap frame
    /// to send during a resize drag rather than a different picture.
    pub draft: bool,
    /// The frontend's request counter, echoed back in the header.
    pub seq: u32,
}

/// One pointer, wheel or key event as the frontend reports it, translated
/// into [`hephaestus::event::Event`] on the render thread — where the
/// document, the frame's hit index and the scaling factor all live. The
/// wire types are `serde` and `Copy`; nothing hephaestus-shaped crosses
/// here, per the `assert_send` guard below.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum InteractEvent {
    /// The cursor moved. CSS pixels relative to the canvas element, like
    /// every frontend coordinate.
    Move { x: f64, y: f64 },
    /// The cursor left the canvas.
    Leave,
    /// A mouse button went down (`button` is the DOM index: 0 primary).
    Down { button: i32 },
    /// A mouse button came back up.
    Up { button: i32 },
    /// A drag began, moved, or ended — the frontend recognizes drags, so
    /// these carry the grab point alongside the current one.
    Drag {
        phase: DragPhaseWire,
        x: f64,
        y: f64,
        origin_x: f64,
        origin_y: f64,
    },
    /// A double-click over the canvas.
    DoubleClick { x: f64, y: f64 },
    /// The wheel turned. `dx` / `dy` are the DOM deltas (down/right
    /// positive), `pixels` whether `deltaMode` reported pixels.
    Wheel {
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
        pixels: bool,
    },
    /// A trackpad pinch (ctrl+wheel): `delta` the relative magnification
    /// change, positive zooming in.
    Pinch { x: f64, y: f64, delta: f64 },
    /// A key went down or came back up.
    Key {
        down: bool,
        key: String,
        modifiers: u32,
        repeat: bool,
    },
    /// The window lost focus: ends any drag in flight.
    Blur,
}

/// Where in a drag one [`InteractEvent::Drag`] falls.
#[derive(Debug, Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DragPhaseWire {
    /// The button went down; position and origin coincide.
    Start,
    /// The cursor moved with the button held.
    Move,
    /// The button came up.
    End,
}

/// The size the window is showing a document at, in the frame wire's terms:
/// device pixels, and `96 × devicePixelRatio` for the dpi. Copy and drag
/// render their payloads at this size — what you see is what you get — since
/// a document *reflows* at a new size rather than scaling, so the natural
/// size would be a different layout from the one on screen.
#[derive(Debug, Clone, Copy, serde::Deserialize)]
pub struct ViewGeometry {
    /// Device pixels across.
    pub width: u32,
    /// Device pixels down.
    pub height: u32,
    /// `96 × devicePixelRatio`.
    pub dpi: f64,
}

/// A unit of work for the render thread.
pub enum Request {
    /// Read these files and open a tab for each.
    Open {
        paths: Vec<PathBuf>,
        reply: Reply<OpenOutcome>,
    },
    /// Forget a document and stop watching it.
    Close { tab: TabId },
    /// Draw one frame.
    ///
    /// The reply is a byte buffer rather than a `Result` because the outcome
    /// rides in the frame header — see [`crate::render::frame`].
    Frame {
        tab: TabId,
        spec: FrameSpec,
        reply: oneshot::Sender<Vec<u8>>,
    },
    /// Switch every open document between its theme and the inverted form.
    SetDark { dark: bool, reply: Reply<()> },
    /// Report what a booting window needs to know.
    ///
    /// The binding is made before the window exists, so this is a pull rather
    /// than a notification and cannot race the window's scripts. It answers
    /// for a window with no document too, which is what lets a new window
    /// adopt the theme the app is already in rather than setting it again.
    Attach {
        tab: Option<TabId>,
        reply: Reply<Attachment>,
    },
    /// Write a document out.
    Export {
        tab: TabId,
        spec: ExportSpec,
        path: PathBuf,
        reply: Reply<ExportReport>,
    },
    /// Write every open document into one folder, each named after its own
    /// file.
    ///
    /// The one request whose scope is the app rather than a window, which
    /// is why it carries no tab.
    ExportAll {
        spec: ExportSpec,
        dir: PathBuf,
        reply: Reply<ExportAllReport>,
    },
    /// Render a document into the per-format payloads a clipboard copy puts
    /// on the pasteboard.
    ///
    /// Only the bytes cross back; writing them to the system clipboard is
    /// the command's job, since the render thread owns documents, not system
    /// services.
    CopyPayloads {
        tab: TabId,
        /// The size the window is showing the document at, which the
        /// payloads are rendered to. `None` falls back to the document's
        /// natural size.
        geometry: Option<ViewGeometry>,
        reply: Reply<ClipboardPayloads>,
    },
    /// Re-read a document from disk.
    ///
    /// `attempt` counts retries of a read that failed in a way that suggests
    /// the file was mid-write; see [`crate::error::retryable`].
    Reload { tab: TabId, attempt: u8 },
    /// Read this window's document's theme back out as JSON, for the sidebar
    /// to render.
    ///
    /// Always the un-inverted theme the document carries — dark mode is a
    /// display mode, not a fact about the file — so a window in dark mode and
    /// one in light mode showing the same document see the same tree.
    GetTheme {
        tab: TabId,
        /// `None` for the document theme, `Some(patch_id)` for a patch's
        /// override layer (answered as `{document, override}`).
        scope: Option<String>,
        reply: Reply<serde_json::Value>,
    },
    /// Report the document's label text, for the sidebar's Labels section.
    ///
    /// `scope` is as in [`Request::GetTheme`]: a patch's labels are its first
    /// plot's own; legend titles belong to the document scope only.
    GetLabels {
        tab: TabId,
        scope: Option<String>,
        reply: Reply<serde_json::Value>,
    },
    /// Replace this document's labels with what the sidebar edited.
    ///
    /// `labels` is the Labels-section JSON the sidebar manages; the render
    /// thread routes each label to the root chrome or the single plot.
    /// `dirty` is the sidebar's own saved-vs-edited comparison, as with
    /// [`Request::SetTheme`].
    SetLabels {
        tab: TabId,
        scope: Option<String>,
        labels: serde_json::Value,
        dirty: bool,
        reply: Reply<()>,
    },
    /// Replace this document's theme with what the sidebar edited.
    ///
    /// `theme` is a full [`hephaestus::plot::theme::Theme`] encoded as JSON;
    /// the render thread deserializes it, carries the previous theme's
    /// `rich_text` and `locale` across (neither round-trips, or needs to —
    /// see [`crate::commands::set_theme`]), and installs the result as the
    /// document's new base theme. Only this document's window redraws:
    /// unlike [`Request::SetDark`], an edited theme belongs to one document.
    SetTheme {
        tab: TabId,
        /// `None` installs `theme` as the document's base theme; `Some(patch)`
        /// treats it as a `ThemePart` JSON (or null, to clear) layered over
        /// the document theme on every plot of that patch.
        scope: Option<String>,
        theme: serde_json::Value,
        /// Whether `theme` differs from what's on disk, per the sidebar's
        /// own bookkeeping — undoing every edit back to the saved theme
        /// clears the dirty star even though a theme was installed.
        dirty: bool,
        reply: Reply<()>,
    },
    /// Load the theme a selection names and apply it: a full theme
    /// replaces the document's base, a theme part layers over it.
    ///
    /// Loading runs on the render thread deliberately (see
    /// [`ThemeSelection`]). The reply is `{kind: "base" | "part",
    /// name}` — which of the two happened is the loaded document's own
    /// kind, not the picker's choice.
    ApplyTheme {
        tab: TabId,
        selection: ThemeSelection,
        /// `None` applies to the document's base; `Some(patch)` layers
        /// a part over that patch's override.
        scope: Option<String>,
        reply: Reply<serde_json::Value>,
    },
    /// Install `tab`'s effective theme as the base of every other open
    /// document — the one theme action whose scope is the app rather
    /// than a window. The reply is how many documents took it, for the
    /// toast.
    ApplyThemeToAll { tab: TabId, reply: Reply<usize> },
    /// Discard every edit the document carries — theme stack, labels,
    /// patch overrides — by rebuilding it from the bytes it was last
    /// read from, without touching the disk. Reload semantics minus the
    /// read: the file's current contents are irrelevant.
    RevertToOriginal { tab: TabId, reply: Reply<()> },
    /// Remove the theme part at `index` from the layers over the
    /// scope's base — the document's, or the patch's override stack.
    /// `false` when there is no such layer — a reload or a base swap
    /// can have cleared them since the parts list was drawn.
    RemoveThemePart {
        tab: TabId,
        index: usize,
        scope: Option<String>,
        reply: Reply<bool>,
    },
    /// Report the scope's base-theme provenance and applied parts, for
    /// the sidebar's themes bar: `{base, parts, can_diff}`. A patch
    /// scope answers a null base and `can_diff: false` — it inherits
    /// the composition's theme and has nothing to diff against.
    GetThemeInfo {
        tab: TabId,
        scope: Option<String>,
        reply: Reply<serde_json::Value>,
    },
    /// Serialize the document's effective theme (base plus any applied
    /// part) as theme YAML in the requested mode, carrying `meta`'s
    /// keys. The reply is the YAML plus the document's name, for the
    /// save dialog's default file name.
    ExportTheme {
        tab: TabId,
        mode: ThemeExportMode,
        meta: ThemeMeta,
        reply: Reply<(String, String)>,
    },
    /// Serialize the scope's adjustments layer as theme-part YAML, for
    /// the sidebar's YAML editor: at document scope the difference
    /// between the effective theme and the base it started from, at a
    /// patch scope the patch's override part. An empty layer answers an
    /// empty string.
    GetAdjustmentsYaml {
        tab: TabId,
        scope: Option<String>,
        reply: Reply<String>,
    },
    /// Parse `yaml` as a theme part and install it as the scope's
    /// adjustments layer, folding over the scope's base and retiring
    /// any named parts — the same materialization a sidebar edit
    /// performs. The reply's error carries the parser's line and
    /// column when it located the problem in the text.
    ApplyAdjustmentsYaml {
        tab: TabId,
        scope: Option<String>,
        yaml: String,
        reply: oneshot::Sender<Result<(), AdjustmentsError>>,
    },
    /// Run one input event through the interactions the document declares.
    ///
    /// Coordinates are CSS pixels, scaled render-thread-side exactly as
    /// [`Request::PickTheme`]'s are. Answers a bitmask: bit 0 the frame on
    /// screen is stale (the frontend re-requests it at its current size —
    /// no resize, so this lands in the same supersession batching a pan
    /// produces), bit 1 the event engaged an interaction (for cursor
    /// affordances and gesture claiming).
    Interact {
        tab: TabId,
        event: InteractEvent,
        reply: Reply<u32>,
    },
    /// Map a click on the canvas to the theme-tree path of whatever is
    /// under it, for the sidebar to filter to.
    ///
    /// `x` and `y` are CSS pixels relative to the canvas element — what a
    /// pointer event hands the frontend — not device pixels. The render
    /// thread has kept the last frame's [`FrameSpec`] alongside the hit
    /// index it built while drawing that frame, and scales by it; a click
    /// against a since-superseded frame (a resize mid-flight, a reload)
    /// answers `None` rather than a path that no longer means what it did.
    PickTheme {
        tab: TabId,
        x: f64,
        y: f64,
        /// `{path, patch}` when anything is under the point — either field
        /// null when the hit doesn't carry it — `Null` when nothing is.
        reply: Reply<serde_json::Value>,
    },
    /// List the document's editable scopes (patches and nested
    /// compositions) for the sidebar's scope switcher.
    ListScopes {
        tab: TabId,
        reply: Reply<serde_json::Value>,
    },
    /// A patch's on-canvas bounds in CSS pixels, for the scope highlight
    /// overlay. `None` until a frame has been drawn, and after any edit —
    /// the same validity window [`Request::PickTheme`] answers in.
    ScopeRect {
        tab: TabId,
        id: String,
        reply: Reply<Option<[f64; 4]>>,
    },
    /// Every label on canvas in CSS pixels, for the label-edit mode's
    /// overlay, plus `scope`'s empty slots (no rect) for the sidebar's
    /// list. Same validity window as [`Request::PickTheme`]: `None` until
    /// a frame is drawn and after any edit.
    LabelSlots {
        tab: TabId,
        scope: Option<String>,
        reply: Reply<Option<serde_json::Value>>,
    },
    /// Open an in-render editing session on a label slot. `true` when
    /// the slot was drawn as markdown on the last frame and the session
    /// could bind to its retained layout.
    LabelEditBegin {
        tab: TabId,
        scope: Option<String>,
        field: Vec<serde_json::Value>,
        reply: Reply<bool>,
    },
    /// Apply one editing operation to the open session; answers the
    /// session state (`None` when no session is open).
    LabelEditOp {
        tab: TabId,
        op: crate::render::session::LabelOp,
        reply: Reply<Option<serde_json::Value>>,
    },
    /// Close the open session. Commit answers the final text; cancel
    /// restores the original and answers `None`.
    LabelEditEnd {
        tab: TabId,
        commit: bool,
        reply: Reply<Option<String>>,
    },
    /// Write this document's current theme back to the file it was opened
    /// from.
    Save { tab: TabId, reply: Reply<()> },
    /// Drop everything and end the thread.
    Shutdown,
}

/// Handle to the render thread, and the whole of Tauri's managed state.
///
/// Deliberately this small. Anything else here would have to be `Send +
/// Sync`, and the interesting state is not.
pub struct Render {
    sender: Mutex<mpsc::Sender<Request>>,
}

impl Render {
    /// Wrap the sending half of the render thread's inbox.
    pub fn new(sender: mpsc::Sender<Request>) -> Self {
        Self {
            sender: Mutex::new(sender),
        }
    }

    /// Queue a request without waiting for it.
    pub fn send(&self, request: Request) -> Result<(), ViewerError> {
        let sender = self
            .sender
            .lock()
            .map_err(|_| ViewerError::RenderThreadGone)?;
        sender
            .send(request)
            .map_err(|_| ViewerError::RenderThreadGone)
    }

    /// Queue a request and wait for its answer.
    pub async fn ask<T>(&self, make: impl FnOnce(Reply<T>) -> Request) -> Result<T, ViewerError> {
        let (tx, rx) = oneshot::channel();
        self.send(make(tx))?;
        rx.await.map_err(|_| ViewerError::Dropped)?
    }

    /// Queue a request whose reply carries an error type other than
    /// [`ViewerError`] and wait for its answer. The transport failures
    /// this side can still produce are [`ViewerError`], mapped into
    /// the caller's error type by `wrap`.
    pub async fn ask_with<T, E>(
        &self,
        make: impl FnOnce(oneshot::Sender<Result<T, E>>) -> Request,
        wrap: impl FnOnce(ViewerError) -> E,
    ) -> Result<T, E> {
        let (tx, rx) = oneshot::channel();
        if let Err(error) = self.send(make(tx)) {
            return Err(wrap(error));
        }
        rx.await.map_err(|_| wrap(ViewerError::Dropped))?
    }

    /// Queue a frame request and wait for the bytes.
    ///
    /// Separate from [`Self::ask`] because a frame reports its outcome inside
    /// the buffer, so there is no `Result` to unwrap.
    pub async fn frame(&self, tab: TabId, spec: FrameSpec) -> Result<Vec<u8>, ViewerError> {
        let (tx, rx) = oneshot::channel();
        self.send(Request::Frame {
            tab,
            spec,
            reply: tx,
        })?;
        rx.await.map_err(|_| ViewerError::Dropped)
    }
}

/// A request has to be able to cross a thread boundary; nothing it carries may
/// be one of the types that cannot.
///
/// This is the guard on the whole design. Adding a field that holds a
/// composition, a scene or anything else built out of `Rc` fails here, at
/// compile time, rather than at the line that tries to send it.
const fn assert_send<T: Send>() {}
const _: () = assert_send::<Request>();
