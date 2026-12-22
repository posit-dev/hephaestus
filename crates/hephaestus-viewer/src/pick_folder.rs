//! The folder picker Export All asks with.
//!
//! It is a save-flow dialog, so its accept button reading "Open" is wrong.
//! The dialog plugin cannot label that button — rfd, which it builds on,
//! exposes no prompt setter — so on macOS the panel is hand-rolled, the
//! same answer the clipboard module reached when the plugin's clipboard
//! could not write parallel flavors. Elsewhere the plugin's picker stands,
//! with its own label.

use std::path::PathBuf;

use tauri::AppHandle;

use crate::error::ViewerError;

/// Ask for the folder to write into, `Ok(None)` being a cancel.
pub async fn pick(app: &AppHandle, title: &str) -> Result<Option<PathBuf>, ViewerError> {
    imp::pick(app, title).await
}

#[cfg(target_os = "macos")]
mod imp {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSModalResponse, NSOpenPanel};
    use objc2_foundation::NSString;
    use tokio::sync::oneshot;

    use super::*;

    /// AppKit's `NSModalResponseOK`, absent from the generated constants.
    const MODAL_OK: NSModalResponse = 1;

    /// Run an `NSOpenPanel` with the button relabeled, modally on the main
    /// thread — a modal panel pumps its own run loop, so blocking there is
    /// the panel working as designed rather than the event loop parked.
    pub async fn pick(app: &AppHandle, title: &str) -> Result<Option<PathBuf>, ViewerError> {
        let (tx, rx) = oneshot::channel();
        let title = title.to_string();
        app.run_on_main_thread(move || {
            let Some(mtm) = MainThreadMarker::new() else {
                let _ = tx.send(None);
                return;
            };
            let panel = NSOpenPanel::openPanel(mtm);
            panel.setCanChooseFiles(false);
            panel.setCanChooseDirectories(true);
            panel.setCanCreateDirectories(true);
            panel.setAllowsMultipleSelection(false);
            panel.setPrompt(Some(&NSString::from_str("Export")));
            panel.setMessage(Some(&NSString::from_str(&title)));
            let chosen = if panel.runModal() == MODAL_OK {
                panel
                    .URL()
                    .and_then(|url| url.path())
                    .map(|path| PathBuf::from(path.to_string()))
            } else {
                None
            };
            let _ = tx.send(chosen);
        })
        .map_err(|error| ViewerError::Rejected(error.to_string()))?;
        rx.await.map_err(|_| ViewerError::Dropped)
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use tauri_plugin_dialog::DialogExt;
    use tokio::sync::oneshot;

    use super::*;

    /// The plugin's folder picker; its accept button is the platform's own
    /// ("Select Folder" on Windows), which reads fine in a save flow.
    pub async fn pick(app: &AppHandle, title: &str) -> Result<Option<PathBuf>, ViewerError> {
        let (tx, rx) = oneshot::channel();
        app.dialog()
            .file()
            .set_title(title)
            .pick_folder(move |chosen| {
                let _ = tx.send(chosen.map(|path| path.into_path()));
            });
        rx.await
            .map_err(|_| ViewerError::Dropped)?
            .transpose()
            .map_err(|error| ViewerError::Rejected(error.to_string()))
    }
}
