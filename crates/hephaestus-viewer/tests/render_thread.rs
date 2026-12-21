//! The render thread driven headlessly: real requests through a real thread,
//! with a recording [`Host`] standing in for the Tauri app.
//!
//! Two properties live here because nothing narrower can show them. A reload
//! must not undo the document it is reloading — neither by re-reading the
//! file a save just wrote, nor by replacing a document that has unsaved
//! edits. And a panic answering one request must cost that document only:
//! every window shares this one thread, so losing it loses them all.
//!
//! Nothing here draws a frame, so no adapter is needed.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex};

use hephaestus::document::{read_document, write_composition, ReadContext, WriteOptions};
use hephaestus_viewer::channel::{FrameSpec, Request, TabId, TabInfo};
use hephaestus_viewer::error::ViewerError;
use hephaestus_viewer::render::{
    frame_geometry, read_capped, reload_gate, spawn_with, Host, ReloadGate, EVENT_RELOADED,
    EVENT_RELOAD_FAILED, MAX_FRAME_PIXELS,
};
use tokio::sync::oneshot;

const FIXTURE: &[u8] = include_bytes!("fixtures/document.hep");

/// Everything the thread told the app.
#[derive(Clone, Default)]
struct Recorder {
    events: Arc<Mutex<Vec<(String, serde_json::Value)>>>,
    forgotten: Arc<Mutex<Vec<TabId>>>,
    /// A tab whose next retitle panics, or 0 for none.
    panic_on_retitle: Arc<AtomicU32>,
}

impl Host for Recorder {
    fn emit<S: serde::Serialize + Clone>(&self, event: &str, payload: S) {
        let payload = serde_json::to_value(payload).expect("payloads serialize");
        self.events
            .lock()
            .unwrap()
            .push((event.to_string(), payload));
    }

    fn retitle(&self, tab: TabId, _title: &str, _dirty: bool) {
        if self.panic_on_retitle.load(Ordering::SeqCst) == tab.0 {
            self.panic_on_retitle.store(0, Ordering::SeqCst);
            panic!("injected panic while retitling tab {tab}");
        }
    }

    fn forget(&self, tab: TabId) {
        self.forgotten.lock().unwrap().push(tab);
    }
}

impl Recorder {
    /// How many times `event` was emitted for `tab`.
    fn count(&self, event: &str, tab: TabId) -> usize {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter(|(name, payload)| name == event && payload["id"] == tab.0)
            .count()
    }

    /// The message of the last `EVENT_RELOAD_FAILED` for `tab`.
    fn last_failure(&self, tab: TabId) -> Option<String> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|(name, payload)| name == EVENT_RELOAD_FAILED && payload["id"] == tab.0)
            .and_then(|(_, payload)| payload["message"].as_str().map(str::to_string))
    }
}

/// A running render thread, shut down on drop.
struct Thread {
    sender: mpsc::Sender<Request>,
    handle: Option<std::thread::JoinHandle<()>>,
    host: Recorder,
    dir: PathBuf,
}

impl Thread {
    fn start(name: &str) -> Self {
        let host = Recorder::default();
        let (sender, handle) = spawn_with(host.clone());
        let dir = std::env::temp_dir().join(format!(
            "hephaestus-render-thread-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self {
            sender,
            handle: Some(handle),
            host,
            dir,
        }
    }

    /// Send a request and wait for its answer.
    fn ask<T>(
        &self,
        make: impl FnOnce(oneshot::Sender<Result<T, ViewerError>>) -> Request,
    ) -> Result<T, ViewerError> {
        let (tx, rx) = oneshot::channel();
        self.sender.send(make(tx)).expect("the thread is running");
        rx.blocking_recv().map_err(|_| ViewerError::Dropped)?
    }

    /// Write `bytes` as `name` in the scratch folder and open it.
    fn open(&self, name: &str, bytes: &[u8]) -> (TabId, PathBuf) {
        let path = self.dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        let outcome = self
            .ask(|reply| Request::Open {
                paths: vec![path.clone()],
                reply,
            })
            .expect("open answers");
        assert!(outcome.failed.is_empty(), "{:?}", outcome.failed[0].message);
        (outcome.opened[0].id, path)
    }

    /// What a window attaching to `tab` would be told.
    fn info(&self, tab: TabId) -> Option<TabInfo> {
        self.ask(|reply| Request::Attach {
            tab: Some(tab),
            reply,
        })
        .expect("attach answers")
        .document
    }

    /// Give `tab` an unsaved edit: its own theme, sent back marked dirty.
    fn make_dirty(&self, tab: TabId) {
        let theme = self
            .ask(|reply| Request::GetTheme {
                tab,
                scope: None,
                reply,
            })
            .expect("the theme reads");
        self.ask(|reply| Request::SetTheme {
            tab,
            scope: None,
            theme: theme["document"].clone(),
            dirty: true,
            reply,
        })
        .expect("the theme installs");
    }

    /// Ask for a reload of `tab` and wait until it has been handled.
    ///
    /// Requests run in arrival order, so once a request queued behind the
    /// reload has its answer, the reload is done.
    fn reload(&self, tab: TabId) {
        self.sender
            .send(Request::Reload { tab, attempt: 0 })
            .unwrap();
        let _ = self.info(tab);
    }
}

impl Drop for Thread {
    fn drop(&mut self) {
        let _ = self.sender.send(Request::Shutdown);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The fixture written out again with a different size hint: a valid
/// document whose bytes differ from the fixture's.
fn changed_fixture() -> Vec<u8> {
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(|| {
            let read = read_document(FIXTURE, ReadContext::builtin()).expect("the fixture reads");
            let options = WriteOptions::new().size_hint(1234.0, 567.0);
            write_composition(&read.composition, &options).expect("the fixture writes")
        })
        .unwrap()
        .join()
        .unwrap()
}

fn write(path: &Path, bytes: &[u8]) {
    std::fs::write(path, bytes).unwrap();
}

#[test]
fn the_gate_skips_identical_bytes_and_holds_dirty_documents() {
    let a = b"one".as_slice();
    let b = b"two".as_slice();
    assert_eq!(reload_gate(a, a, false, false), ReloadGate::Unchanged);
    assert_eq!(reload_gate(a, a, true, false), ReloadGate::Unchanged);
    assert_eq!(reload_gate(a, b, false, false), ReloadGate::Reload);
    assert_eq!(reload_gate(a, b, true, false), ReloadGate::Hold);
    assert_eq!(reload_gate(a, b, true, true), ReloadGate::Hold);
    // A clean document whose banner describes a failed read re-reads, which
    // is what clears the banner once the file is whole again.
    assert_eq!(reload_gate(a, a, false, true), ReloadGate::Reload);
}

#[test]
fn a_save_does_not_reload_the_document_it_wrote() {
    let thread = Thread::start("self-save");
    let (tab, path) = thread.open("saved.hep", FIXTURE);

    thread.make_dirty(tab);
    thread
        .ask(|reply| Request::Save { tab, reply })
        .expect("the save lands");
    // The save's own write, arriving as the watcher would report it.
    thread.reload(tab);

    assert_eq!(thread.host.count(EVENT_RELOADED, tab), 0);
    assert_eq!(thread.info(tab).unwrap().generation, 0, "nothing re-read");

    // The control: a real change from outside still reloads.
    write(&path, &changed_fixture());
    thread.reload(tab);
    assert!(thread.host.count(EVENT_RELOADED, tab) >= 1);
    assert!(thread.info(tab).unwrap().generation >= 1);
}

#[test]
fn a_dirty_document_is_not_reloaded_over() {
    let thread = Thread::start("dirty");
    let (tab, path) = thread.open("dirty.hep", FIXTURE);

    thread.make_dirty(tab);
    write(&path, &changed_fixture());
    thread.reload(tab);

    let info = thread.info(tab).unwrap();
    assert_eq!(thread.host.count(EVENT_RELOADED, tab), 0);
    assert_eq!(info.generation, 0, "the edited document stays on screen");
    let stale = info.stale.expect("the window is told the file moved on");
    assert!(stale.contains("unsaved edits"), "{stale}");
    assert_eq!(
        thread.host.last_failure(tab).as_deref(),
        Some(stale.as_str())
    );

    // Saving writes the edits over the change, and the banner goes.
    thread
        .ask(|reply| Request::Save { tab, reply })
        .expect("the save lands");
    assert_eq!(thread.info(tab).unwrap().stale, None);
}

#[test]
fn a_panic_costs_one_document_and_not_the_thread() {
    let thread = Thread::start("panic");
    let (victim, _) = thread.open("victim.hep", FIXTURE);
    let (survivor, _) = thread.open("survivor.hep", FIXTURE);

    // A theme install retitles its document; this one panics doing so.
    thread
        .host
        .panic_on_retitle
        .store(victim.0, Ordering::SeqCst);
    let theme = thread
        .ask(|reply| Request::GetTheme {
            tab: victim,
            scope: None,
            reply,
        })
        .unwrap();
    let answer = thread.ask(|reply| Request::SetTheme {
        tab: victim,
        scope: None,
        theme: theme["document"].clone(),
        dirty: true,
        reply,
    });
    assert!(
        matches!(answer, Err(ViewerError::Dropped)),
        "the panicking request's reply is dropped: {answer:?}"
    );

    // The thread is still answering, the other document is untouched, and
    // the one that panicked is gone and its window told why.
    assert!(thread.info(survivor).is_some());
    thread
        .ask(|reply| Request::GetTheme {
            tab: survivor,
            scope: None,
            reply,
        })
        .expect("the survivor still answers");
    thread.make_dirty(survivor);
    assert!(thread.info(victim).is_none(), "the victim was closed");
    assert!(thread.host.forgotten.lock().unwrap().contains(&victim));
    let message = thread
        .host
        .last_failure(victim)
        .expect("the victim's window is told");
    assert!(message.contains("injected panic"), "{message}");

    // A path that was open can be opened again afresh.
    let (reopened, _) = thread.open("victim.hep", FIXTURE);
    assert_ne!(reopened, victim);
}

#[test]
fn an_oversized_file_is_refused_before_it_is_read() {
    let dir = std::env::temp_dir().join(format!("hephaestus-capped-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("big.hep");
    write(&path, &[0u8; 4096]);

    assert_eq!(read_capped(&path, 4096).unwrap().len(), 4096);
    let error = read_capped(&path, 4095).unwrap_err();
    assert!(matches!(error, ViewerError::TooLarge { .. }), "{error}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_frame_past_the_pixel_ceiling_is_refused() {
    let spec = |width, height, draft| FrameSpec {
        width,
        height,
        dpi: 192.0,
        draft,
        seq: 1,
    };
    // An 8K display's worth draws.
    assert!(frame_geometry(&spec(7680, 4320, false)).is_ok());
    // The texture limit on both sides is a gigabyte of pixels: refused.
    let side = hephaestus::backend::MAX_TEXTURE_DIMENSION;
    assert!(u64::from(side) * u64::from(side) > MAX_FRAME_PIXELS);
    assert!(frame_geometry(&spec(side, side, false)).is_err());
    // …but its draft is a quarter of that, and within the ceiling.
    assert!(frame_geometry(&spec(side, side, true)).is_ok());
}
