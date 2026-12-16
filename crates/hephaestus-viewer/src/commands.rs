//! The commands the frontend invokes.
//!
//! Every one of them is `async`. A plain `#[tauri::command]` runs on the main
//! thread and all of these wait on the render thread, so a synchronous one
//! would park the event loop for the length of a frame — the very thread the
//! window needs to resize at all.
//!
//! **Most of them take `window` and derive the document from it.** One window
//! shows one document for its whole life (see [`crate::windows`]), so a tab id
//! on the wire would be a second source of truth for something the window
//! already is — and the frontend never has to name a document it is not
//! showing.
//!
//! The dialogs are opened from here rather than from JavaScript. A dialog
//! reached from Rust needs no capability entry, and the frontend has no
//! bundler, so the alternative would be hand-rolling
//! `invoke('plugin:dialog|…')` payloads against a permission list.

use std::path::PathBuf;

use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};
use tauri_plugin_dialog::DialogExt;
use tokio::sync::oneshot;

use crate::channel::{Attachment, FrameSpec, OpenOutcome, Render, Request};
use crate::error::ViewerError;
use crate::render::export::{ExportFormat, ExportReport, ExportSpec};
use crate::render::frame;
use crate::windows::{self, DirtyTabs, Quitting, WindowMap};

/// Broadcast when the theme is inverted, so every window redraws.
///
/// Inversion is a window-wide preference rather than a per-document one, and
/// the window that was clicked is not the only one showing a plot.
pub const EVENT_THEME: &str = "theme-changed";

/// What this window is showing, and which theme the app is in.
///
/// Called once as a window boots. A window created *for* a document is bound
/// to it before it exists, so this is the answer rather than a race — and a
/// window created empty gets no document and shows the drop target. The theme
/// rides along so a second window adopts the mode the app is already in
/// instead of deciding again from the desktop's setting.
#[tauri::command]
pub async fn attach(
    app: AppHandle,
    window: WebviewWindow,
    render: State<'_, Render>,
) -> Result<Attachment, ViewerError> {
    let tab = app.state::<WindowMap>().tab_for(window.label());
    render.ask(|reply| Request::Attach { tab, reply }).await
}

/// Ask for files with the system's open dialog, then show them.
///
/// Cancelling is not a failure: it comes back as an outcome with nothing in
/// it, so the frontend has one code path.
#[tauri::command]
pub async fn open_dialog(
    app: AppHandle,
    window: WebviewWindow,
    render: State<'_, Render>,
) -> Result<OpenOutcome, ViewerError> {
    let (tx, rx) = oneshot::channel();
    app.dialog()
        .file()
        .set_title("Open plot document")
        .add_filter("Plot document", &["hep"])
        .pick_files(move |chosen| {
            let _ = tx.send(chosen);
        });

    let paths = match rx.await.map_err(|_| ViewerError::Dropped)? {
        Some(chosen) => chosen
            .into_iter()
            .filter_map(|file| file.into_path().ok())
            .collect::<Vec<_>>(),
        None => Vec::new(),
    };
    open(&app, &window, render, paths).await
}

/// Open the documents at `paths`. Used by the drag-drop handler.
#[tauri::command]
pub async fn open_paths(
    app: AppHandle,
    window: WebviewWindow,
    render: State<'_, Render>,
    paths: Vec<PathBuf>,
) -> Result<OpenOutcome, ViewerError> {
    open(&app, &window, render, paths).await
}

/// Read `paths` and put each in a window, reusing this one if it is empty.
async fn open(
    app: &AppHandle,
    window: &WebviewWindow,
    render: State<'_, Render>,
    paths: Vec<PathBuf>,
) -> Result<OpenOutcome, ViewerError> {
    if paths.is_empty() {
        return Ok(OpenOutcome {
            opened: Vec::new(),
            failed: Vec::new(),
        });
    }
    let outcome = render.ask(|reply| Request::Open { paths, reply }).await?;
    windows::present(app, Some(window.label()), &outcome.opened);
    Ok(outcome)
}

/// Draw one frame of whatever this window is showing.
///
/// Returns a raw byte buffer rather than JSON — a frame is millions of pixels,
/// and a JSON array of them is not a thing to send. Nothing here fails: an
/// unusable request, an empty window and a frame overtaken by a newer one all
/// come back as a header saying so, because a frontend that has to catch an
/// exception on every resize step is a frontend that logs noise on every
/// resize step. See [`crate::render::frame`] for the layout.
#[tauri::command]
pub async fn render_frame(
    app: AppHandle,
    window: WebviewWindow,
    spec: FrameSpec,
) -> tauri::ipc::Response {
    // `AppHandle` rather than `State` so this can return a bare `Response`:
    // an async command taking a borrowed argument is required to return a
    // `Result`, and an infallible one would be a lie about where the outcome
    // lives.
    let tab = app.state::<WindowMap>().tab_for(window.label());
    let bytes = match (tab, app.try_state::<Render>()) {
        (Some(tab), Some(render)) => match render.frame(tab, spec).await {
            Ok(bytes) => bytes,
            Err(error) => frame::error_frame(tab.0, spec.seq, &error.to_string()),
        },
        // An empty window asking for a frame is not an error — it is a window
        // whose document was closed while a request was in flight.
        (None, _) => frame::no_document(spec.seq),
        (_, None) => frame::error_frame(0, spec.seq, &ViewerError::RenderThreadGone.to_string()),
    };
    tauri::ipc::Response::new(bytes)
}

/// Switch every open document between its theme and the inverted form.
#[tauri::command]
pub async fn set_dark(
    app: AppHandle,
    render: State<'_, Render>,
    dark: bool,
) -> Result<(), ViewerError> {
    render.ask(|reply| Request::SetDark { dark, reply }).await?;
    // Every window's plot changed, and only one of them was clicked.
    let _ = app.emit(EVENT_THEME, dark);
    Ok(())
}

/// Ask where to write, then write this window's document there.
#[tauri::command]
pub async fn export_document(
    app: AppHandle,
    window: WebviewWindow,
    render: State<'_, Render>,
    spec: ExportSpec,
    suggested_name: String,
) -> Result<ExportReport, ViewerError> {
    let tab = app
        .state::<WindowMap>()
        .tab_for(window.label())
        .ok_or_else(|| ViewerError::Rejected("this window has no document to export".into()))?;

    let format = spec.format;
    let (tx, rx) = oneshot::channel();
    app.dialog()
        .file()
        .set_title(format!("Export as {}", format.label()))
        .set_file_name(default_file_name(&suggested_name, format))
        .add_filter(format.label(), &[format.extension()])
        .save_file(move |chosen| {
            let _ = tx.send(chosen);
        });

    let path = rx
        .await
        .map_err(|_| ViewerError::Dropped)?
        .ok_or(ViewerError::Canceled)?
        .into_path()
        .map_err(|error| ViewerError::Rejected(error.to_string()))?;

    render
        .ask(|reply| Request::Export {
            tab,
            spec,
            path,
            reply,
        })
        .await
}

/// Read this window's document's theme as JSON, for the sidebar to render.
///
/// Always the un-inverted theme the document carries: dark mode is a display
/// mode the window is in, not a fact about the file, so the sidebar edits the
/// one theme regardless of which mode is on screen.
#[tauri::command]
pub async fn get_theme(
    window: WebviewWindow,
    render: State<'_, Render>,
    scope: Option<String>,
) -> Result<serde_json::Value, ViewerError> {
    let tab = tab_for(&window)?;
    render
        .ask(|reply| Request::GetTheme { tab, scope, reply })
        .await
}

/// The document's editable scopes — patches and nested compositions in
/// walk order — for the sidebar's scope switcher.
#[tauri::command]
pub async fn list_scopes(
    window: WebviewWindow,
    render: State<'_, Render>,
) -> Result<serde_json::Value, ViewerError> {
    let tab = tab_for(&window)?;
    render.ask(|reply| Request::ListScopes { tab, reply }).await
}

/// A patch's on-canvas bounds in CSS pixels — `[x, y, width, height]` —
/// for the sidebar's scope highlight. `None` when no frame has been drawn
/// yet, or the geometry has moved since the last one.
#[tauri::command]
pub async fn scope_rect(
    window: WebviewWindow,
    render: State<'_, Render>,
    id: String,
) -> Result<Option<[f64; 4]>, ViewerError> {
    let tab = tab_for(&window)?;
    render
        .ask(|reply| Request::ScopeRect { tab, id, reply })
        .await
}

/// Every label on canvas — including the active scope's injected
/// placeholders — in CSS pixels, for the label-edit mode's overlay. `None`
/// when no frame has been drawn yet, or the geometry has moved since the
/// last one.
#[tauri::command]
pub async fn label_slots(
    window: WebviewWindow,
    render: State<'_, Render>,
) -> Result<Option<serde_json::Value>, ViewerError> {
    let tab = tab_for(&window)?;
    render.ask(|reply| Request::LabelSlots { tab, reply }).await
}

/// Open an in-render editing session on a label slot. `field` is the
/// Labels-JSON path — `["title"]`, `["axis","left"]`,
/// `["legends",2,"title"]`. `true` when the slot was drawn as markdown
/// on the last frame and the session bound to its retained layout; a
/// `false` answer means the slot's theme element needs `markdown: true`
/// and a fresh frame first.
#[tauri::command]
pub async fn label_edit_begin(
    window: WebviewWindow,
    render: State<'_, Render>,
    scope: Option<String>,
    field: Vec<serde_json::Value>,
) -> Result<bool, ViewerError> {
    let tab = tab_for(&window)?;
    render
        .ask(|reply| Request::LabelEditBegin {
            tab,
            scope,
            field,
            reply,
        })
        .await
}

/// Apply one editing operation to the open session; answers the
/// session state (working text, caret rect, toolbar style), or `null`
/// when no session is open.
#[tauri::command]
pub async fn label_edit_op(
    window: WebviewWindow,
    render: State<'_, Render>,
    op: crate::render::session::LabelOp,
) -> Result<Option<serde_json::Value>, ViewerError> {
    let tab = tab_for(&window)?;
    render
        .ask(|reply| Request::LabelEditOp { tab, op, reply })
        .await
}

/// Close the open session. Commit answers the final text; cancel
/// restores the original text and answers `null`.
#[tauri::command]
pub async fn label_edit_end(
    window: WebviewWindow,
    render: State<'_, Render>,
    commit: bool,
) -> Result<Option<String>, ViewerError> {
    let tab = tab_for(&window)?;
    render
        .ask(|reply| Request::LabelEditEnd { tab, commit, reply })
        .await
}

/// Enter, move or leave label-edit mode: while on, the given scope's unset
/// label slots render with placeholder text, so an empty label is laid out
/// and clickable where it will live. `scope` is `null` for the document;
/// `on: false` ignores it.
#[tauri::command]
pub async fn set_label_placeholders(
    window: WebviewWindow,
    render: State<'_, Render>,
    on: bool,
    scope: Option<String>,
) -> Result<(), ViewerError> {
    let tab = tab_for(&window)?;
    let scope = if on { Some(scope) } else { None };
    render
        .ask(|reply| Request::SetLabelPlaceholders { tab, scope, reply })
        .await
}

/// The document's label text — title, subtitle, caption, axis titles and
/// legend titles — for the sidebar's Labels section.
#[tauri::command]
pub async fn get_labels(
    window: WebviewWindow,
    render: State<'_, Render>,
    scope: Option<String>,
) -> Result<serde_json::Value, ViewerError> {
    let tab = tab_for(&window)?;
    render
        .ask(|reply| Request::GetLabels { tab, scope, reply })
        .await
}

/// Replace this window's document's labels with what the sidebar edited.
///
/// `labels` is the JSON shape [`get_labels`] answers, minus the
/// display-only fields; the render thread recomputes which level each
/// label belongs to (root chrome vs the single plot) from the document's
/// structure, so a stale frontend can't write a label to the wrong one.
/// `dirty` drives the window title's unsaved-edits star, as in
/// [`set_theme`].
#[tauri::command]
pub async fn set_labels(
    window: WebviewWindow,
    render: State<'_, Render>,
    scope: Option<String>,
    labels: serde_json::Value,
    dirty: bool,
) -> Result<(), ViewerError> {
    let tab = tab_for(&window)?;
    render
        .ask(|reply| Request::SetLabels {
            tab,
            scope,
            labels,
            dirty,
            reply,
        })
        .await
}

/// The system font families, for the sidebar's family picker.
///
/// Window-independent: the list is a fact about the machine, not the
/// document, so it takes no state and touches no render thread.
#[tauri::command]
pub async fn list_fonts() -> Vec<String> {
    let mut collection = fontique::Collection::new(fontique::CollectionOptions::default());
    let mut names: Vec<String> = collection.family_names().map(str::to_owned).collect();
    names.sort_by_key(|name| name.to_lowercase());
    names.dedup();
    names
}

/// One variation axis of a family, for the sidebar's axes picker.
#[derive(serde::Serialize)]
pub struct AxisInfo {
    /// The 4-byte axis tag (`wght`, `opsz`, …).
    tag: String,
    /// A display name for the registered tags, the tag itself otherwise.
    name: String,
    /// Axis minimum / default / maximum.
    min: f32,
    default: f32,
    max: f32,
}

/// What the sidebar's font pickers need to know about a family: its
/// variable axes and the layout feature tags its GSUB/GPOS tables carry.
/// Both empty for a family the machine does not have, and for a generic
/// category — there is no concrete face to interrogate.
#[derive(serde::Serialize, Default)]
pub struct FontInfo {
    /// Variation axes, in the font's own order.
    axes: Vec<AxisInfo>,
    /// Feature tags, sorted and deduplicated across GSUB and GPOS.
    features: Vec<String>,
}

/// A 4-byte OpenType tag as its ASCII string.
fn tag_string(tag: skrifa::raw::types::Tag) -> String {
    String::from_utf8_lossy(&tag.into_bytes()).into_owned()
}

/// Interrogate a named family for the sidebar's features and axes pickers.
/// Reads the first face of the family — axes and features are a property
/// of the family as far as a theme is concerned.
///
/// Window-independent, like [`list_fonts`]: this is a fact about a font on
/// the machine, not about any document.
#[tauri::command]
pub async fn font_info(family: String) -> FontInfo {
    use skrifa::raw::TableProvider;
    use skrifa::MetadataProvider;

    let Some((data, index)) = hephaestus::text::font_faces_for_family(&family)
        .into_iter()
        .next()
    else {
        return FontInfo::default();
    };
    let Ok(font) = skrifa::FontRef::from_index(&data, index) else {
        return FontInfo::default();
    };
    let axes = font
        .axes()
        .iter()
        .map(|axis| {
            let tag = tag_string(axis.tag());
            let name = match tag.as_str() {
                "wght" => "Weight".to_owned(),
                "wdth" => "Width".to_owned(),
                "opsz" => "Optical size".to_owned(),
                "ital" => "Italic".to_owned(),
                "slnt" => "Slant".to_owned(),
                "GRAD" => "Grade".to_owned(),
                _ => tag.clone(),
            };
            AxisInfo {
                tag,
                name,
                min: axis.min_value(),
                default: axis.default_value(),
                max: axis.max_value(),
            }
        })
        .collect();
    let mut features = Vec::new();
    fn collect(out: &mut Vec<String>, list: skrifa::raw::tables::layout::FeatureList<'_>) {
        out.extend(
            list.feature_records()
                .iter()
                .map(|record| tag_string(record.feature_tag())),
        );
    }
    if let Ok(list) = font.gsub().and_then(|table| table.feature_list()) {
        collect(&mut features, list);
    }
    if let Ok(list) = font.gpos().and_then(|table| table.feature_list()) {
        collect(&mut features, list);
    }
    features.sort();
    features.dedup();
    FontInfo { axes, features }
}

/// Replace this window's document's theme with what the sidebar edited.
///
/// `theme` is a full theme encoded as JSON, built by re-serializing
/// [`get_theme`]'s answer with the sidebar's edits applied. The sidebar's
/// schema exposes neither `rich_text` nor `locale`; `rich_text` round-trips
/// untouched with the rest of the JSON, while the render thread carries
/// `locale` over from the document's current theme before installing the
/// rest. Only this window redraws: unlike [`set_dark`], an edited theme
/// belongs to the one document it was edited on, so nothing is broadcast.
#[tauri::command]
pub async fn set_theme(
    window: WebviewWindow,
    render: State<'_, Render>,
    scope: Option<String>,
    theme: serde_json::Value,
    dirty: bool,
) -> Result<(), ViewerError> {
    let tab = tab_for(&window)?;
    render
        .ask(|reply| Request::SetTheme {
            tab,
            scope,
            theme,
            dirty,
            reply,
        })
        .await
}

/// Map a click on the canvas to whatever is under it.
///
/// `x` and `y` are CSS pixels relative to the canvas element, as a pointer
/// event on the frontend reports them — not device pixels, and not adjusted
/// for a draft frame's half resolution; the render thread has kept what it
/// needs to make that adjustment itself. Answers `{path, patch}` — the
/// theme-tree path for the sidebar to filter to, and the patch the click
/// landed in for its scope switcher — with either field null when the hit
/// doesn't carry it, and `null` altogether when nothing is there to name:
/// no frame drawn yet, the click missed everything, or a stale index.
#[tauri::command]
pub async fn pick_theme_element(
    window: WebviewWindow,
    render: State<'_, Render>,
    x: f64,
    y: f64,
) -> Result<serde_json::Value, ViewerError> {
    let tab = tab_for(&window)?;
    render
        .ask(|reply| Request::PickTheme { tab, x, y, reply })
        .await
}

/// Write this window's document back to the file it was opened from.
///
/// Unlike [`export_document`], there is no dialog: a save always targets the
/// document's own path, the same way a text editor's ⌘S does.
#[tauri::command]
pub async fn save_document(
    window: WebviewWindow,
    render: State<'_, Render>,
) -> Result<(), ViewerError> {
    let tab = tab_for(&window)?;
    render.ask(|reply| Request::Save { tab, reply }).await
}

/// This window's document, or the error every theme and save command reports
/// when there isn't one.
fn tab_for(window: &WebviewWindow) -> Result<crate::channel::TabId, ViewerError> {
    window
        .app_handle()
        .state::<WindowMap>()
        .tab_for(window.label())
        .ok_or_else(|| ViewerError::Rejected("this window has no document open".into()))
}

/// The document's own name carrying the target format's extension.
///
/// A save dialog pre-filled with `plot.hep` when PNG was asked for is how a
/// document gets overwritten by its own picture.
fn default_file_name(suggested: &str, format: ExportFormat) -> String {
    let stem = std::path::Path::new(suggested)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "plot".to_string());
    format!("{stem}.{}", format.extension())
}

/// The close sheet's Cancel: stand down a quit in progress, if any.
///
/// Unlike the other commands this waits on nothing — but the module's every
/// command is `async` (see the module doc), and this keeps that rule from
/// growing an exception over a lock.
#[tauri::command]
pub async fn cancel_quit(app: AppHandle) {
    app.state::<Quitting>().cancel();
}

/// The close sheet's Don't Save or successful Save, asked *before* the
/// window goes away — after a `destroy()` the webview is gone and the IPC
/// would never arrive. If a quit is in progress and no *other* document is
/// dirty (this window's tab may still be on the list), let the quit through
/// and answer `true`, in which case the exit itself tears the window down;
/// otherwise answer `false` and the frontend destroys its own window. A held
/// close aborts a quit outright (see [`Quitting`]), so the sheet's answers
/// have to re-ask for it; with several dirty windows, each answer comes here
/// and only the last finds the slate clean.
#[tauri::command]
pub async fn quit_if_clean(app: AppHandle, window: WebviewWindow) -> Result<bool, ViewerError> {
    if !app.state::<Quitting>().is_quitting() {
        return Ok(false);
    }
    let tab = app.state::<WindowMap>().tab_for(window.label());
    if app.state::<DirtyTabs>().any_except(tab) {
        return Ok(false);
    }
    if let Some(render) = app.try_state::<Render>() {
        let _ = render.send(Request::Shutdown);
    }
    app.exit(0);
    Ok(true)
}
