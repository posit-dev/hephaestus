//! One window per document, and the map that says which shows what.
//!
//! The model is a document app's rather than a browser's: a window shows one
//! document for its whole life, and opening a second document opens a second
//! window. **On macOS that is what buys native tabs.** Every window carries
//! the same `tabbingIdentifier`, so AppKit groups them into a real tab bar —
//! with drag-to-reorder, drag-out-to-detach, ⌘⇧[ and ], and Merge All Windows,
//! none of which a tab strip drawn in a webview can offer. The tab's label is
//! the window's title, which is why the title is set to the file name.
//!
//! The binding lives here rather than in the frontend, and that is what
//! removes a race the previous shape had to work around: a window is bound to
//! its document *before* it is created, so its scripts can simply ask what
//! they are showing ([`crate::commands::attach`]) and there is never a moment
//! where a document has arrived and there is nobody to tell.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use tauri::{AppHandle, Emitter, Manager, Runtime, WebviewUrl, WebviewWindowBuilder};

use crate::channel::{Render, Request, TabId, TabInfo};

/// Groups every window into one native tab bar on macOS.
///
/// Any stable string does; windows sharing it are tabbable together.
#[cfg(target_os = "macos")]
pub const TABBING_IDENTIFIER: &str = "plot-document";

/// Size a document window opens at, in logical pixels.
const DEFAULT_SIZE: (f64, f64) = (1100.0, 760.0);

/// Smallest useful window. A plot re-solves at any size, but below this the
/// chrome is most of it.
const MIN_SIZE: (f64, f64) = (480.0, 360.0);

/// Emitted to a single window when it is given a document to show.
///
/// The payload is the document's [`TabInfo`]. A window that was created for a
/// document already knows through [`crate::commands::attach`]; this is for the
/// other order, where a window that was empty is given one.
pub const EVENT_BOUND: &str = "document-bound";

/// Emitted to a window whose close was held because its document is dirty.
///
/// The answer — save, discard or cancel — is the frontend's to give: saving
/// needs the window's own edit state, and discarding still wants a word with
/// the user first. The payload says whether the close came from a quit (see
/// [`Quitting`]).
pub const EVENT_CONFIRM_CLOSE: &str = "confirm-close";

/// The `confirm-close` payload.
#[derive(Clone, serde::Serialize)]
pub struct ConfirmClose {
    /// Whether the held close was a quit asking, so the sheet's answer can
    /// resume the quit (Don't Save, a successful Save) or abort it (Cancel).
    pub quit: bool,
}

/// Whether a quit is in progress.
///
/// macOS delivers ⌘Q as an `ExitRequested` followed by a `CloseRequested` per
/// window, and a dirty window holding its close *aborts the quit* — the
/// frontend destroying that window afterwards does not resume it. So the quit
/// is remembered here: the sheet's Don't Save and successful Save destroy
/// their window and then call [`crate::commands::quit_if_clean`], which lets
/// the quit through once no dirty document remains, and Cancel calls
/// [`crate::commands::cancel_quit`] to stand it down. With several dirty
/// windows each sheet answers for itself; the last one through lets the quit
/// happen.
#[derive(Default)]
pub struct Quitting(AtomicBool);

impl Quitting {
    /// Note that a quit was asked for.
    pub fn begin(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// Stand a remembered quit down, on the sheet's Cancel.
    pub fn cancel(&self) {
        self.0.store(false, Ordering::Relaxed);
    }

    /// Whether a quit is in progress.
    pub fn is_quitting(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// Which documents carry unsaved edits, mirrored off the render thread.
///
/// `dirty` lives with the document, and the document lives on the
/// render thread — which a `CloseRequested` handler cannot wait for, since
/// it may be mid-frame and the answer is due immediately. The render thread
/// keeps this mirror current through `retitle`, the one place every dirty
/// transition already passes through, so the close handler's read is a
/// mutex rather than a round-trip.
#[derive(Default)]
pub struct DirtyTabs {
    dirty: Mutex<HashSet<TabId>>,
}

impl DirtyTabs {
    /// Record `tab`'s dirty state.
    pub fn set(&self, tab: TabId, dirty: bool) {
        let Ok(mut set) = self.dirty.lock() else {
            return;
        };
        if dirty {
            set.insert(tab);
        } else {
            set.remove(&tab);
        }
    }

    /// Whether `tab` has unsaved edits.
    pub fn is_dirty(&self, tab: TabId) -> bool {
        self.dirty
            .lock()
            .map(|set| set.contains(&tab))
            .unwrap_or(false)
    }

    /// Drop `tab`, on the document's close.
    pub fn forget(&self, tab: TabId) {
        if let Ok(mut set) = self.dirty.lock() {
            set.remove(&tab);
        }
    }

    /// Whether any document *but* `except` is dirty — the condition a
    /// resumed quit waits on, asked before the answering window has gone
    /// away, when its own tab may still be on the list.
    pub fn any_except(&self, except: Option<TabId>) -> bool {
        self.dirty
            .lock()
            .map(|set| set.iter().any(|tab| Some(*tab) != except))
            .unwrap_or(false)
    }
}

/// Paths that arrived before the app was ready to open them.
///
/// **This is needed because `RunEvent::Opened` can fire before `setup` runs.**
/// Measured, not assumed: on a first launch by double-click the Apple Event is
/// delivered ~9 ms *before* the setup hook, so `Render` is not managed yet.
/// Reaching for it then panics inside the spawned task that would have opened
/// the document, and a panic in a spawned task is swallowed — so the file was
/// silently dropped and the app came up empty. Buffering instead, and draining
/// at the end of `setup`, is what makes a double-click work on the first try
/// rather than the second.
#[derive(Default)]
pub struct PendingOpens {
    paths: Mutex<Vec<PathBuf>>,
}

impl PendingOpens {
    /// Hold `paths` until the app can open them.
    pub fn queue(&self, paths: Vec<PathBuf>) {
        if let Ok(mut held) = self.paths.lock() {
            held.extend(paths);
        }
    }

    /// Take everything buffered.
    pub fn drain(&self) -> Vec<PathBuf> {
        self.paths
            .lock()
            .map(|mut held| std::mem::take(&mut *held))
            .unwrap_or_default()
    }
}

/// Which window shows which document.
#[derive(Default)]
pub struct WindowMap {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    /// Window label to the document it shows, or `None` while it shows none.
    bound: HashMap<String, Option<TabId>>,
    next: u32,
}

/// What [`WindowMap::claim_vacant`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Claim {
    /// The window was vacant and now shows the document.
    Bound,
    /// Another window already shows the document; it is named here.
    Shown(String),
    /// The window is showing something else, or does not exist.
    Occupied,
}

impl WindowMap {
    /// Take a label for a window about to be built, bound to `tab` from the
    /// start — or, when another window already shows `tab`, that window's
    /// label as the error.
    ///
    /// The check and the binding are one locked step, and the binding exists
    /// before the window does, so a webview that boots fast enough to
    /// `attach` before `build()` returns still finds its document, and two
    /// concurrent opens of one document cannot each make a window for it.
    pub fn reserve(&self, tab: Option<TabId>) -> Result<String, String> {
        let Ok(mut inner) = self.inner.lock() else {
            return Ok("doc-fallback".to_string());
        };
        if let Some(existing) = tab.and_then(|tab| inner.label_for(tab)) {
            return Err(existing);
        }
        inner.next += 1;
        let label = format!("doc-{}", inner.next);
        inner.bound.insert(label.clone(), tab);
        Ok(label)
    }

    /// Give `label` the document `tab` if, and only if, the window is vacant
    /// and no other window already shows `tab` — checked and bound under one
    /// lock, so two documents arriving at once cannot both land in the one
    /// empty window.
    pub fn claim_vacant(&self, label: &str, tab: TabId) -> Claim {
        let Ok(mut inner) = self.inner.lock() else {
            return Claim::Occupied;
        };
        if let Some(existing) = inner.label_for(tab) {
            return Claim::Shown(existing);
        }
        match inner.bound.get_mut(label) {
            Some(slot @ None) => {
                *slot = Some(tab);
                Claim::Bound
            }
            _ => Claim::Occupied,
        }
    }

    /// The document a window shows.
    pub fn tab_for(&self, label: &str) -> Option<TabId> {
        self.inner.lock().ok()?.bound.get(label).copied().flatten()
    }

    /// The window bound to `tab`, if any — including one reserved and not
    /// yet built.
    pub fn label_for(&self, tab: TabId) -> Option<String> {
        self.inner.lock().ok()?.label_for(tab)
    }

    /// Whether a window exists and is showing nothing.
    ///
    /// The one window this is true of is the empty one the app opens when it
    /// is launched with no document — and reusing it is what stops opening a
    /// file from leaving a stray blank window behind.
    pub fn is_vacant(&self, label: &str) -> bool {
        let Ok(inner) = self.inner.lock() else {
            return false;
        };
        matches!(inner.bound.get(label), Some(None))
    }

    /// Leave whichever window shows `tab` showing nothing, so it can be
    /// filled again the way an empty window is.
    pub fn unbind(&self, tab: TabId) {
        if let Ok(mut inner) = self.inner.lock() {
            for bound in inner.bound.values_mut() {
                if *bound == Some(tab) {
                    *bound = None;
                }
            }
        }
    }

    /// Forget a window, reporting the document it was showing.
    pub fn forget(&self, label: &str) -> Option<TabId> {
        self.inner.lock().ok()?.bound.remove(label).flatten()
    }

    /// How many windows are open.
    pub fn count(&self) -> usize {
        self.inner
            .lock()
            .map(|inner| inner.bound.len())
            .unwrap_or(0)
    }
}

impl Inner {
    fn label_for(&self, tab: TabId) -> Option<String> {
        self.bound
            .iter()
            .find(|(_, bound)| **bound == Some(tab))
            .map(|(label, _)| label.clone())
    }
}

/// Open a window, showing `document` if there is one.
///
/// Returns the new window's label — or, when another window already shows
/// `document`, brings that one forward and returns its label. Failure to build
/// a window is reported and swallowed: it is not recoverable and not worth
/// taking the app down for.
pub fn open_window<R: Runtime>(app: &AppHandle<R>, document: Option<&TabInfo>) -> Option<String> {
    match app
        .state::<WindowMap>()
        .reserve(document.map(|info| info.id))
    {
        Ok(label) => build_window(app, label, document),
        Err(existing) => {
            focus(app, &existing);
            Some(existing)
        }
    }
}

/// Build the window for a label [`WindowMap::reserve`] has already bound.
fn build_window<R: Runtime>(
    app: &AppHandle<R>,
    label: String,
    document: Option<&TabInfo>,
) -> Option<String> {
    #[allow(unused_mut)]
    let mut builder = WebviewWindowBuilder::new(app, &label, WebviewUrl::App("index.html".into()))
        .title(title_for(document))
        .inner_size(DEFAULT_SIZE.0, DEFAULT_SIZE.1)
        .min_inner_size(MIN_SIZE.0, MIN_SIZE.1)
        .resizable(true);

    // The whole of Tier 2 in one call. Windows and Linux have no counterpart,
    // so there they are simply separate windows.
    #[cfg(target_os = "macos")]
    {
        builder = builder.tabbing_identifier(TABBING_IDENTIFIER);
    }

    let window = match builder.build() {
        Ok(window) => window,
        Err(error) => {
            eprintln!("hephaestus-viewer: cannot open a window: {error}");
            // The binding was made ahead of the window; with no window to
            // show it, the document would be unreachable.
            if let Some(tab) = app.state::<WindowMap>().forget(&label) {
                if let Some(render) = app.try_state::<Render>() {
                    let _ = render.send(Request::Close { tab });
                }
            }
            return None;
        }
    };

    // Closing the window is closing the document — there is no other way to
    // reach one, so keeping it open would leak a composition and a watch.
    let handle = app.clone();
    let owned = label.clone();
    window.on_window_event(move |event| {
        match event {
            // A dirty document asks before going away: hold the close and
            // let the window put up the save sheet. The frontend destroys
            // the window itself once the choice is made, which skips this
            // event and so cannot re-ask.
            tauri::WindowEvent::CloseRequested { api, .. } => {
                let tab = handle.state::<WindowMap>().tab_for(&owned);
                let dirty = tab.is_some_and(|tab| handle.state::<DirtyTabs>().is_dirty(tab));
                if dirty {
                    api.prevent_close();
                    let quit = handle.state::<Quitting>().is_quitting();
                    let _ = handle.emit_to(&owned, EVENT_CONFIRM_CLOSE, ConfirmClose { quit });
                }
            }
            tauri::WindowEvent::Destroyed => {
                if let Some(tab) = handle.state::<WindowMap>().forget(&owned) {
                    handle.state::<DirtyTabs>().forget(tab);
                    if let Some(render) = handle.try_state::<Render>() {
                        let _ = render.send(Request::Close { tab });
                    }
                }
            }
            _ => {}
        }
    });

    Some(label)
}

/// Show `documents`, reusing `asking` if it is an empty window.
///
/// The first document goes to the window that asked when that window has
/// nothing in it, which is what makes File ▸ Open from a blank window fill
/// that window rather than opening a second one beside it. Everything after
/// the first gets a window of its own.
pub fn present<R: Runtime>(app: &AppHandle<R>, asking: Option<&str>, documents: &[TabInfo]) {
    let map = app.state::<WindowMap>();
    let mut reusable = asking;

    for document in documents {
        if let Some(label) = reusable.take() {
            match map.claim_vacant(label, document.id) {
                Claim::Bound => {
                    if let Some(window) = app.get_webview_window(label) {
                        let _ = window.set_title(&title_for(Some(document)));
                        let _ = window.set_focus();
                    }
                    let _ = app.emit_to(label, EVENT_BOUND, document.clone());
                    continue;
                }
                // Already in a window: bring it forward, and keep the empty
                // one for the next document.
                Claim::Shown(existing) => {
                    focus(app, &existing);
                    reusable = Some(label);
                    continue;
                }
                Claim::Occupied => {}
            }
        }
        // A document already open is already in a window; `open_window`
        // brings it forward rather than opening a second one onto the file.
        open_window(app, Some(document));
    }
}

/// Bring the window `label` forward, if it has been built.
fn focus<R: Runtime>(app: &AppHandle<R>, label: &str) {
    if let Some(window) = app.get_webview_window(label) {
        let _ = window.set_focus();
    }
}

/// The label of the window showing `tab`, if any.
pub(crate) fn label_showing<R: Runtime>(app: &AppHandle<R>, tab: TabId) -> Option<String> {
    app.state::<WindowMap>().label_for(tab)
}

/// Window title, which on macOS is also the text on its tab.
fn title_for(document: Option<&TabInfo>) -> String {
    match document {
        Some(info) => info.title.clone(),
        None => "HEP Editor".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dirty_tabs_mirror_the_render_thread() {
        let tabs = DirtyTabs::default();
        assert!(!tabs.is_dirty(TabId(1)));
        tabs.set(TabId(1), true);
        assert!(tabs.is_dirty(TabId(1)));
        tabs.set(TabId(1), false);
        assert!(!tabs.is_dirty(TabId(1)));
        tabs.set(TabId(2), true);
        tabs.forget(TabId(2));
        assert!(!tabs.is_dirty(TabId(2)));
    }

    #[test]
    fn a_reserved_window_is_bound_before_it_is_built() {
        // `attach` from a webview that boots before `build()` returns has to
        // find its document already there.
        let map = WindowMap::default();
        let label = map.reserve(Some(TabId(7))).expect("nothing shows tab 7");
        assert_eq!(map.tab_for(&label), Some(TabId(7)));
        assert_eq!(map.label_for(TabId(7)), Some(label.clone()));
        // A second open of the same document is pointed at the first window.
        assert_eq!(map.reserve(Some(TabId(7))), Err(label));
        // An empty window always gets a label of its own.
        let empty = map.reserve(None).expect("empty windows never collide");
        assert!(map.is_vacant(&empty));
    }

    #[test]
    fn a_vacant_window_is_claimed_once() {
        let map = WindowMap::default();
        let empty = map.reserve(None).unwrap();
        assert_eq!(map.claim_vacant(&empty, TabId(1)), Claim::Bound);
        // The window is no longer vacant: a second document goes elsewhere.
        assert_eq!(map.claim_vacant(&empty, TabId(2)), Claim::Occupied);
        assert_eq!(map.tab_for(&empty), Some(TabId(1)));
        // A document already shown is reported, not bound twice.
        let other = map.reserve(None).unwrap();
        assert_eq!(map.claim_vacant(&other, TabId(1)), Claim::Shown(empty));
        assert!(map.is_vacant(&other));
        assert_eq!(map.claim_vacant("doc-missing", TabId(3)), Claim::Occupied);
    }

    #[test]
    fn concurrent_claims_bind_one_document_per_window() {
        // Two opens racing for the one empty window: exactly one wins, and
        // the window shows that one.
        for _ in 0..200 {
            let map = std::sync::Arc::new(WindowMap::default());
            let empty = map.reserve(None).unwrap();
            let threads: Vec<_> = (1..=4)
                .map(|n| {
                    let map = std::sync::Arc::clone(&map);
                    let empty = empty.clone();
                    std::thread::spawn(move || map.claim_vacant(&empty, TabId(n)))
                })
                .collect();
            let claims: Vec<Claim> = threads.into_iter().map(|t| t.join().unwrap()).collect();
            let won: Vec<_> = claims.iter().filter(|c| **c == Claim::Bound).collect();
            assert_eq!(won.len(), 1, "{claims:?}");
            assert!(map.tab_for(&empty).is_some());
        }
    }

    #[test]
    fn early_paths_are_held_until_drained() {
        // The whole of the first-launch double-click fix: an Apple Event that
        // arrives before `setup` has to survive until there is something to
        // open it with.
        let pending = PendingOpens::default();
        assert!(pending.drain().is_empty());

        pending.queue(vec![PathBuf::from("/tmp/a.hep")]);
        pending.queue(vec![PathBuf::from("/tmp/b.hep")]);
        let drained = pending.drain();
        assert_eq!(drained.len(), 2, "both events should survive");

        // Draining is a take, so setup cannot open the same file twice.
        assert!(pending.drain().is_empty());
    }
}
