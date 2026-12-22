//! Dragging the plot out of the window, as a file.
//!
//! Unlike the clipboard, where parallel flavors let the destination pick its
//! favorite, a dragged file list is *N items* — dropping three files on a
//! slide deck inserts three objects. So a drag carries a single file, the
//! best format for the platform: PDF on macOS, where Keynote and
//! Illustrator both treat a dropped PDF as vector, and SVG elsewhere, which
//! PowerPoint inserts as a vector drawing. Shift during the gesture asks
//! for the PNG fallback instead, for destinations that want pixels.
//!
//! The payloads are the clipboard's (`render::export::ClipboardPayloads`);
//! what is here is only the file materialization and the native drag.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::error::ViewerError;
use crate::render::export::ClipboardPayloads;

/// Which payload a drag offers, as the frontend names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DragFormat {
    /// The platform's best vector flavor.
    Auto,
    /// The raster fallback.
    Png,
}

impl DragFormat {
    /// The payload's file extension on this platform.
    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
    fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            #[cfg(target_os = "macos")]
            Self::Auto => "pdf",
            #[cfg(not(target_os = "macos"))]
            Self::Auto => "svg",
        }
    }
}

/// A 1×1 transparent PNG, for the cursor image when no raster payload
/// exists: the `drag` crate *panics* on an image it cannot decode, so
/// handing it a vector file as its own icon is not an option.
#[cfg(not(target_os = "linux"))]
const EMPTY_ICON: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x0d, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x62, 0x00, 0x01, 0x00,
    0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44,
    0xae, 0x42, 0x60, 0x82,
];

/// How long a drag's scratch directory is kept. No completion hook fires on
/// every platform, so reclamation is by age — and an hour is far past any
/// real gesture, while short enough that the temp directory does not fill
/// with one PDF per drag.
const RETENTION: Duration = Duration::from_secs(3600);

/// Sequence number giving each drag its own scratch directory.
static NEXT_DRAG: AtomicU64 = AtomicU64::new(0);

/// Refuse early where no native drag can start, so the failure reaches the
/// frontend as an error rather than a log line nobody is watching. GTK's
/// drag wants the `gtk::ApplicationWindow`, which Tauri does not expose —
/// the same refusal as the clipboard copy's.
#[cfg(target_os = "linux")]
pub fn check_supported() -> Result<(), ViewerError> {
    Err(ViewerError::Rejected(
        "dragging a plot out is not implemented on Linux".into(),
    ))
}

/// Every other platform the viewer ships on can start a drag.
#[cfg(not(target_os = "linux"))]
pub fn check_supported() -> Result<(), ViewerError> {
    Ok(())
}

/// Materialize the drag's file in a fresh scratch directory and return its
/// path.
///
/// A drag source hands the OS a *path*, so the payload has to exist on disk
/// for the length of the gesture — and a gesture from another window can
/// still be in flight when the next drag starts, so each drag gets its own
/// numbered directory under a per-process root rather than emptying a shared
/// one. Stale directories are reclaimed by age: there is no completion hook
/// that fires on every platform, so deletion on drop is not available.
pub fn materialize(
    title: &str,
    payloads: &ClipboardPayloads,
    format: DragFormat,
) -> Result<PathBuf, ViewerError> {
    let root = scratch_root();
    reclaim(&root);
    let dir = root.join(NEXT_DRAG.fetch_add(1, Ordering::Relaxed).to_string());
    std::fs::create_dir_all(&dir)
        .map_err(|error| ViewerError::Rejected(format!("cannot create {dir:?}: {error}")))?;

    let bytes = match format {
        DragFormat::Png => payloads.png.as_deref().ok_or_else(|| {
            ViewerError::Rejected(
                "no raster flavor: this machine has no working GPU adapter".into(),
            )
        })?,
        #[cfg(target_os = "macos")]
        DragFormat::Auto => &payloads.pdf,
        #[cfg(not(target_os = "macos"))]
        DragFormat::Auto => &payloads.svg,
    };

    let path = dir.join(format!("{}.{}", sanitize(title), format.extension()));
    std::fs::write(&path, bytes).map_err(|e| ViewerError::io(&path, e))?;
    Ok(path)
}

/// The per-process directory holding every drag's numbered scratch directory.
fn scratch_root() -> PathBuf {
    std::env::temp_dir().join(format!("hephaestus-drag-{}", std::process::id()))
}

/// Remove this process's whole scratch tree, best-effort; run when the app
/// exits, since nothing after that can still be dragging the files.
pub fn cleanup() {
    let _ = std::fs::remove_dir_all(scratch_root());
}

/// Remove scratch directories older than [`RETENTION`], best-effort: a
/// directory that cannot be inspected or removed is left for the OS's own
/// temp cleaner.
fn reclaim(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .map(|modified| modified.elapsed().unwrap_or_default() > RETENTION)
            .unwrap_or(false);
        if stale {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// A file name for the drag: the document's title, reduced to something no
/// filesystem balks at.
fn sanitize(title: &str) -> String {
    let stem = title
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            c => c,
        })
        .collect::<String>()
        .trim_matches([' ', '.'])
        .to_string();
    if stem.is_empty() {
        "plot".to_string()
    } else {
        stem
    }
}

/// Begin the OS drag for `file`, with the PNG payload as the cursor image
/// when there is one.
///
/// The caller hands over the window **on the main thread**: the macOS half
/// of `drag::start_drag` assumes one (`MainThreadMarker::new_unchecked`),
/// and the Windows half pumps its own modal message loop for the gesture's
/// duration either way.
#[cfg(not(target_os = "linux"))]
pub fn begin(window: &tauri::WebviewWindow, file: PathBuf, icon: Option<Vec<u8>>) {
    let image = match icon {
        Some(bytes) => drag::Image::Raw(bytes),
        None => drag::Image::Raw(EMPTY_ICON.to_vec()),
    };
    let result = drag::start_drag(
        window,
        drag::DragItem::Files(vec![file]),
        image,
        |result, _| {
            if !matches!(result, drag::DragResult::Dropped) {
                eprintln!("hephaestus-viewer: drag ended without a drop");
            }
        },
        drag::Options::default(),
    );
    if let Err(error) = result {
        eprintln!("hephaestus-viewer: drag could not start: {error}");
    }
}

/// Unreachable: [`check_supported`] refuses the command before anything is
/// materialized. Kept so the module compiles on Linux.
#[cfg(target_os = "linux")]
pub fn begin(_window: &tauri::WebviewWindow, _file: PathBuf, _icon: Option<Vec<u8>>) {
    eprintln!("hephaestus-viewer: dragging a plot out is not implemented on Linux");
}
