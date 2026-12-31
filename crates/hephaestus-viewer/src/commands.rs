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
use crate::render::export::{ExportAllReport, ExportFormat, ExportReport, ExportSpec};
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

/// Ask for a folder, then write every open document into it, each named
/// after its own file with the format's extension.
///
/// The one export command whose scope is the app rather than a window: no
/// tab is looked up because every document is in it.
#[tauri::command]
pub async fn export_all_documents(
    app: AppHandle,
    render: State<'_, Render>,
    spec: ExportSpec,
) -> Result<ExportAllReport, ViewerError> {
    let title = format!("Export every plot as {}", spec.format.label());
    let dir = crate::pick_folder::pick(&app, &title)
        .await?
        .ok_or(ViewerError::Canceled)?;

    render
        .ask(|reply| Request::ExportAll { spec, dir, reply })
        .await
}

/// What a clipboard copy put up, for the toast.
#[derive(Debug, Clone, serde::Serialize)]
pub struct CopyReport {
    /// The flavors now on the clipboard, best first (`PDF`, `SVG`, `PNG`).
    pub formats: Vec<String>,
    /// Whatever the writers could not express exactly, as in
    /// [`ExportReport::warnings`].
    pub warnings: Vec<String>,
}

/// Copy this window's document to the clipboard as parallel flavors.
///
/// The render thread produces the payloads — every clipboard destination
/// then picks the flavor it likes best — and the pasteboard write happens
/// here rather than there, since a native clipboard call can block and the
/// render thread owns documents, not system services.
#[tauri::command]
pub async fn copy_plot(
    window: WebviewWindow,
    render: State<'_, Render>,
    geometry: Option<crate::channel::ViewGeometry>,
) -> Result<CopyReport, ViewerError> {
    let tab = tab_for(&window)?;
    let payloads = render
        .ask(|reply| Request::CopyPayloads {
            tab,
            geometry,
            reply,
        })
        .await?;
    let warnings = payloads.warnings.clone();
    let formats = crate::clipboard::write(&payloads)?
        .into_iter()
        .map(str::to_string)
        .collect();
    Ok(CopyReport { formats, warnings })
}

/// Drag this window's document out of the window as a file.
///
/// Shares the clipboard copy's payloads; the gesture is Alt+drag on the
/// canvas (Shift for the raster flavor). The native drag starts on the main
/// thread, which the `drag` crate's macOS half assumes without checking.
#[tauri::command]
pub async fn drag_plot(
    app: AppHandle,
    window: WebviewWindow,
    render: State<'_, Render>,
    format: Option<crate::drag::DragFormat>,
    geometry: Option<crate::channel::ViewGeometry>,
) -> Result<(), ViewerError> {
    crate::drag::check_supported()?;
    let tab = tab_for(&window)?;
    let payloads = render
        .ask(|reply| Request::CopyPayloads {
            tab,
            geometry,
            reply,
        })
        .await?;
    // The title carries a trailing " *" while the document has unsaved edits.
    let title = window.title().unwrap_or_else(|_| "plot".into());
    let title = title.strip_suffix(" *").unwrap_or(&title);
    let stem = title.strip_suffix(".hep").unwrap_or(title);
    let file = crate::drag::materialize(
        stem,
        &payloads,
        format.unwrap_or(crate::drag::DragFormat::Auto),
    )?;
    // The PNG flavor is rendered at the window's own size — the plot as
    // shown where the gesture began — so it doubles as the cursor image.
    let icon = payloads.png.clone();
    app.run_on_main_thread(move || crate::drag::begin(&window, file, icon))
        .map_err(|error| ViewerError::Rejected(error.to_string()))?;
    Ok(())
}

/// Grow or shrink this window by `dw` × `dh` CSS pixels.
///
/// A delta rather than an absolute size: the caller's unit is the *canvas*,
/// and only the frontend knows how much of the window is not canvas
/// (titlebar, toolbar, an open sidebar). Sizing the canvas exactly is what
/// makes a copy or a drag deterministic, since both render at the view's
/// size.
#[tauri::command]
pub async fn resize_window_by(window: WebviewWindow, dw: f64, dh: f64) -> Result<(), ViewerError> {
    if !dw.is_finite() || !dh.is_finite() {
        return Err(ViewerError::Rejected(
            "a window cannot be resized by a non-finite amount".into(),
        ));
    }
    let scale = window
        .scale_factor()
        .map_err(|error| ViewerError::Rejected(error.to_string()))?;
    let size = window
        .inner_size()
        .map_err(|error| ViewerError::Rejected(error.to_string()))?
        .to_logical::<f64>(scale);
    let target = tauri::LogicalSize::new((size.width + dw).max(1.0), (size.height + dh).max(1.0));

    // Refuse what the screen cannot hold rather than letting the OS decide:
    // macOS silently clamps the window to the screen, which would leave the
    // canvas — and the next copy — a different size from the one asked for,
    // with nothing saying so. Windows does not clamp at all, so the check
    // is the only consistent behavior.
    if let Some(monitor) = window
        .current_monitor()
        .map_err(|error| ViewerError::Rejected(error.to_string()))?
    {
        let work = monitor.work_area().size.to_logical::<f64>(scale);
        if target.width > work.width || target.height > work.height {
            // Points as well as CSS pixels, since the dialog thinks in
            // physical units: 1 pt is 96/72 CSS px.
            return Err(ViewerError::Rejected(format!(
                "a {:.0} × {:.0} px window does not fit on this screen — \
                 the most that fits is about {:.0} × {:.0} px ({:.0} × {:.0} pt)",
                target.width,
                target.height,
                work.width,
                work.height,
                work.width * 72.0 / 96.0,
                work.height * 72.0 / 96.0,
            )));
        }
    }
    window
        .set_size(target)
        .map_err(|error| ViewerError::Rejected(error.to_string()))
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

/// Every label on canvas in CSS pixels, for the label-edit mode's overlay,
/// plus `scope`'s empty slots (no rect) for the sidebar's list. `None`
/// when no frame has been drawn yet, or the geometry has moved since the
/// last one.
#[tauri::command]
pub async fn label_slots(
    window: WebviewWindow,
    render: State<'_, Render>,
    scope: Option<String>,
) -> Result<Option<serde_json::Value>, ViewerError> {
    let tab = tab_for(&window)?;
    render
        .ask(|reply| Request::LabelSlots { tab, scope, reply })
        .await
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

/// Ask for an image file with the system's open dialog — the label
/// editor's image button. Cancelling is not a failure, as in
/// [`open_dialog`]: it answers `null`. A pick answers the path as a
/// string, to be named verbatim in the markdown tag the frontend
/// inserts.
#[tauri::command]
pub async fn pick_image(app: AppHandle) -> Result<Option<String>, ViewerError> {
    let (tx, rx) = oneshot::channel();
    app.dialog()
        .file()
        .set_title("Insert image")
        .add_filter("Image", &["png", "jpg", "jpeg", "tif", "tiff", "webp"])
        .pick_file(move |chosen| {
            let _ = tx.send(chosen);
        });
    let path = rx
        .await
        .map_err(|_| ViewerError::Dropped)?
        .and_then(|file| file.into_path().ok());
    Ok(path.map(|p| p.to_string_lossy().into_owned()))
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
    static FAMILIES: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    if let Some(names) = FAMILIES.get() {
        return names.clone();
    }
    // Enumerating the system collection is slow; do it off the async workers,
    // once per process.
    tokio::task::spawn_blocking(|| {
        FAMILIES
            .get_or_init(|| {
                let mut collection =
                    fontique::Collection::new(fontique::CollectionOptions::default());
                let mut names: Vec<String> = collection.family_names().map(str::to_owned).collect();
                names.sort_by_key(|name| name.to_lowercase());
                names.dedup();
                names
            })
            .clone()
    })
    .await
    .unwrap_or_default()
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

/// Install this window's document's theme on every other open document.
///
/// The whole base-theme state crosses — base, layered parts and
/// provenance — so each document's themes bar reads exactly what this
/// window's does, diff exports included. Answers how many other
/// documents there were to take it, for the toast. The documents
/// themselves are told over [`crate::render::EVENT_THEME_APPLIED`],
/// since only this window knows it asked.
#[tauri::command]
pub async fn apply_theme_to_all(
    window: WebviewWindow,
    render: State<'_, Render>,
) -> Result<usize, ViewerError> {
    let tab = tab_for(&window)?;
    render
        .ask(|reply| Request::ApplyThemeToAll { tab, reply })
        .await
}

/// Discard every edit made to this window's document since it was last
/// read from disk: theme base, parts, adjustments, labels and patch
/// overrides all go back, and the dirty star with them.
///
/// Rebuilds from the bytes the document was last read as rather than
/// re-reading the file — reverting is about the edits, not about whatever
/// the file has become since. The window refreshes itself on the reply;
/// no other window shows this document, so nothing is broadcast.
#[tauri::command]
pub async fn revert_to_original(
    window: WebviewWindow,
    render: State<'_, Render>,
) -> Result<(), ViewerError> {
    let tab = tab_for(&window)?;
    render
        .ask(|reply| Request::RevertToOriginal { tab, reply })
        .await
}

/// The themes the picker can offer: the built-in variants, then the
/// registry's entries.
///
/// Window-independent, like [`list_fonts`]: the registry is a fact about
/// the machine's theme folders, not about any document, so this touches
/// no render thread. The scan runs on every call — the picker calls it
/// as it opens — so a file dropped into a theme folder appears without
/// a restart.
#[tauri::command]
pub async fn list_themes() -> Result<serde_json::Value, ViewerError> {
    use hephaestus::plot::theme::ThemeSearchPath;
    let registry = ThemeSearchPath::from_environment()
        .scan()
        .map_err(|e| ViewerError::Rejected(format!("the theme folders could not be read: {e}")))?;
    Ok(theme_list_json(&registry))
}

/// The picker payload: `builtins` (always present), `themes` (the
/// registry's entries, sorted by name) and `shadowed` (entries a
/// higher-precedence folder hid), as JSON.
fn theme_list_json(registry: &hephaestus::plot::theme::ThemeRegistry) -> serde_json::Value {
    let builtins: Vec<_> = BUILTIN_THEMES
        .iter()
        .map(|(name, label)| serde_json::json!({ "name": name, "label": label }))
        .collect();
    let themes: Vec<_> = registry
        .entries()
        .map(|(name, meta, path)| {
            let kind = match registry.kind(name) {
                Some(hephaestus::plot::theme::ThemeKind::Theme) => "theme",
                _ => "part",
            };
            serde_json::json!({
                "name": name,
                "kind": kind,
                "description": meta.description,
                "version": meta.version,
                "path": path.display().to_string(),
            })
        })
        .collect();
    let shadowed: Vec<_> = registry
        .shadowed()
        .map(|(name, path)| serde_json::json!({ "name": name, "path": path.display().to_string() }))
        .collect();
    serde_json::json!({ "builtins": builtins, "themes": themes, "shadowed": shadowed })
}

/// The built-in variants the picker lists ahead of the registry
/// entries: `(name, picker label)`.
const BUILTIN_THEMES: &[(&str, &str)] = &[
    ("default", "Default"),
    ("dark", "Dark"),
    ("minimal", "Minimal"),
    ("classic", "Classic"),
    ("bw", "BW"),
    ("void", "Void"),
];

/// Apply a theme from the picker to this window's document: a full
/// theme replaces the base, a theme part layers over it.
///
/// Exactly one of `name` (a registry entry), `builtin` (a built-in
/// variant) or `document` (the theme the file came with, back after a
/// picker base replaced it) selects the theme. `scope` is the sidebar's
/// editing scope: `None` applies to the document, a patch id layers a
/// part over that patch's override (a full theme is refused there — a
/// patch inherits the composition's base). Which of the two outcomes
/// happens is the selection's own kind, not the caller's
/// choice — a part-kind registry entry applies as a layer however it
/// was picked. The selection crosses the channel as a name rather than
/// a loaded theme (see [`crate::channel::ThemeSelection`]). Answers
/// `{kind: "base" | "part", name}` so the sidebar can update its
/// themes bar.
#[tauri::command]
pub async fn apply_theme(
    window: WebviewWindow,
    render: State<'_, Render>,
    name: Option<String>,
    builtin: Option<String>,
    document: Option<bool>,
    scope: Option<String>,
) -> Result<serde_json::Value, ViewerError> {
    let tab = tab_for(&window)?;
    let selection = match (name, builtin, document.unwrap_or(false)) {
        (Some(name), None, false) => crate::channel::ThemeSelection::Registry(name),
        (None, Some(name), false) => {
            let &(name, _) = BUILTIN_THEMES
                .iter()
                .find(|(n, _)| *n == name)
                .ok_or_else(|| ViewerError::Rejected(format!("unknown built-in theme `{name}`")))?;
            crate::channel::ThemeSelection::Builtin(name)
        }
        (None, None, true) => crate::channel::ThemeSelection::Document,
        _ => {
            return Err(ViewerError::Rejected(
                "exactly one of `name`, `builtin` or `document` selects a theme".into(),
            ))
        }
    };
    render
        .ask(|reply| Request::ApplyTheme {
            tab,
            selection,
            scope,
            reply,
        })
        .await
}

/// Remove the theme part at `index` from the layers over the scope's
/// base — the document's, or the patch's override stack. `false` when
/// there is no such layer — the parts list the click came from can be
/// stale after a reload or a base swap cleared them.
#[tauri::command]
pub async fn remove_theme_part(
    window: WebviewWindow,
    render: State<'_, Render>,
    index: usize,
    scope: Option<String>,
) -> Result<bool, ViewerError> {
    let tab = tab_for(&window)?;
    render
        .ask(|reply| Request::RemoveThemePart {
            tab,
            index,
            scope,
            reply,
        })
        .await
}

/// The scope's base-theme provenance and applied parts, for the
/// sidebar's themes bar: `{base, parts, can_diff}`. A patch scope
/// answers a null base — it inherits the composition's theme.
#[tauri::command]
pub async fn theme_info(
    window: WebviewWindow,
    render: State<'_, Render>,
    scope: Option<String>,
) -> Result<serde_json::Value, ViewerError> {
    let tab = tab_for(&window)?;
    render
        .ask(|reply| Request::GetThemeInfo { tab, scope, reply })
        .await
}

/// Ask for a theme file with the system's open dialog and apply it: a
/// full theme replaces the base, a theme part layers over it, and a
/// `_brand.yml` synthesizes a base from the brand's palette and
/// typography.
///
/// `scope` is the sidebar's editing scope: `None` imports onto the
/// document's base, a patch id layers a part over that patch's
/// override.
///
/// Cancelling is not a failure, as in [`open_dialog`]: it answers
/// `null`. A successful answer is `{kind: "base" | "part", name}`, as
/// in [`apply_theme`].
#[tauri::command]
pub async fn import_theme(
    app: AppHandle,
    window: WebviewWindow,
    render: State<'_, Render>,
    scope: Option<String>,
) -> Result<serde_json::Value, ViewerError> {
    let tab = tab_for(&window)?;
    let (tx, rx) = oneshot::channel();
    app.dialog()
        .file()
        .set_title("Import theme")
        .add_filter("Theme", &["yml", "yaml"])
        .pick_file(move |chosen| {
            let _ = tx.send(chosen);
        });
    let Some(path) = rx
        .await
        .map_err(|_| ViewerError::Dropped)?
        .and_then(|file| file.into_path().ok())
    else {
        return Ok(serde_json::Value::Null);
    };
    render
        .ask(|reply| Request::ApplyTheme {
            tab,
            selection: crate::channel::ThemeSelection::ImportFile(path),
            scope,
            reply,
        })
        .await
}

/// The agalma theme format's JSON Schema, for the sidebar YAML
/// editor's linting, completion and hover. Window-independent, like
/// [`list_themes`]: the schema is a fact about the format, not about
/// any document.
#[tauri::command]
pub async fn theme_yaml_schema() -> String {
    static SCHEMA: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    SCHEMA
        .get_or_init(hephaestus::plot::theme::theme_schema_json)
        .clone()
}

/// Serialize this window's document's adjustments layer as theme-part
/// YAML, for the sidebar's YAML editor: at document scope the
/// difference between the effective theme and the base it started
/// from, at a patch scope the patch's override part. An empty layer
/// answers an empty string.
#[tauri::command]
pub async fn get_adjustments_yaml(
    window: WebviewWindow,
    render: State<'_, Render>,
    scope: Option<String>,
) -> Result<String, ViewerError> {
    let tab = tab_for(&window)?;
    render
        .ask(|reply| Request::GetAdjustmentsYaml { tab, scope, reply })
        .await
}

/// Parse `yaml` as a theme part and install it as this window's
/// document's adjustments layer, replacing what the sidebar or a
/// previous application put there: folded over the base at document
/// scope, or installed as the patch's override. The error carries the
/// parser's line and column when it located the problem in the text.
#[tauri::command]
pub async fn apply_adjustments_yaml(
    window: WebviewWindow,
    render: State<'_, Render>,
    scope: Option<String>,
    yaml: String,
) -> Result<(), crate::channel::AdjustmentsError> {
    let tab = tab_for(&window)
        .map_err(|error| crate::channel::AdjustmentsError::message(error.to_string()))?;
    render
        .ask_with(
            |reply| Request::ApplyAdjustmentsYaml {
                tab,
                scope,
                yaml,
                reply,
            },
            |error| crate::channel::AdjustmentsError::message(error.to_string()),
        )
        .await
}

/// Serialize this window's document's theme as theme YAML and ask
/// where to write it.
///
/// `mode` is `standalone` (self-contained), `diff` (sparse, with
/// `extends` naming the base the theme was picked from) or `part`
/// (the same difference, naming no base). `meta` carries the document
/// metadata keys the frontend's dialog collected. The diff modes need
/// a base with provenance — one installed from the picker or an
/// import — and fail against a document-carried theme. Cancelling the
/// save dialog is not a failure: it answers `null` rather than the
/// written path.
#[tauri::command]
pub async fn export_theme(
    app: AppHandle,
    window: WebviewWindow,
    render: State<'_, Render>,
    mode: crate::channel::ThemeExportMode,
    meta: Option<crate::channel::ThemeMeta>,
) -> Result<serde_json::Value, ViewerError> {
    let tab = tab_for(&window)?;
    let (yaml, document) = render
        .ask(|reply| Request::ExportTheme {
            tab,
            mode,
            meta: meta.unwrap_or_default(),
            reply,
        })
        .await?;
    let stem = std::path::Path::new(&document)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "plot".to_string());
    let (tx, rx) = oneshot::channel();
    app.dialog()
        .file()
        .set_title("Export theme")
        .set_file_name(format!("{stem}-theme.yaml"))
        .add_filter("Theme", &["yaml"])
        .save_file(move |chosen| {
            let _ = tx.send(chosen);
        });
    let Some(path) = rx
        .await
        .map_err(|_| ViewerError::Dropped)?
        .and_then(|file| file.into_path().ok())
    else {
        return Ok(serde_json::Value::Null);
    };
    std::fs::write(&path, yaml).map_err(|e| ViewerError::io(&path, e))?;
    Ok(serde_json::json!(path.display().to_string()))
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

/// Run one pointer, wheel or key event through the interactions the
/// document declares.
///
/// The frontend recognizes drags and double-clicks (the canvas is a
/// raster image, so the DOM gives click-count natively) and sends the
/// synthesized gestures alongside the raw stream; the render thread
/// scales coordinates against the frame on screen exactly as
/// [`pick_theme_element`]'s are scaled. Answers a bitmask: bit 0 the
/// frame is stale and should be re-requested at the current size — a
/// domain changed with the geometry untouched, so this lands in the
/// same supersession batching a pan produces — bit 1 the event engaged
/// an interaction, for gesture claiming and cursor affordances.
#[tauri::command]
pub async fn interact(
    window: WebviewWindow,
    render: State<'_, Render>,
    event: crate::channel::InteractEvent,
) -> Result<u32, ViewerError> {
    let tab = tab_for(&window)?;
    render
        .ask(|reply| Request::Interact { tab, event, reply })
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
