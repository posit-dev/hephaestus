//! A desktop viewer for hephaestus plot documents.
//!
//! A `.hep` carries a plot's *configuration* rather than a picture of it, so
//! the thing to do with one on a desktop is re-solve it at the size of the
//! window it is shown in — resizing reflows, it does not scale. That is what
//! this is: a Tauri shell whose webview is chrome and canvas only, over a
//! native Rust core that reads documents and rasterizes them on the GPU.
//!
//! **There is no wasm here.** The two existing document consumers are browser
//! clients; this one links `hephaestus` natively, rasterizes through
//! `vello-hybrid`, and sends finished pixels to the webview. Because the
//! webview owns presentation there is no surface to share and no
//! `render_to_texture` path — [`Renderer::render_to_buffer`] normalizes to
//! straight alpha on both backends, which is byte-for-byte what canvas
//! `putImageData` wants.
//!
//! Two structural facts to know before reading anything else. A
//! [`PlotComposition`] is deliberately neither `Send` nor `Sync`, so one
//! thread owns every open document and everything else talks to it over a
//! channel ([`render`], [`channel`]). And **one window shows one document**,
//! which is what earns a native tab bar on macOS rather than a drawn one
//! ([`windows`]).
//!
//! [`Renderer::render_to_buffer`]: hephaestus::Renderer::render_to_buffer
//! [`PlotComposition`]: hephaestus::plot::PlotComposition

pub mod channel;
pub mod clipboard;
pub mod commands;
pub mod drag;
pub mod error;
pub mod pick_folder;
pub mod render;
pub mod watch;
pub mod windows;

use std::path::{Path, PathBuf};

use tauri::menu::{Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::{AppHandle, Emitter, Manager, Runtime};

use channel::{Render, Request};
use windows::{DirtyTabs, PendingOpens, Quitting, WindowMap};

/// Emitted to the focused window when a menu item it owns the meaning of is
/// chosen. The payload is the item's id.
///
/// Menu items are routed to a window rather than acted on here because most of
/// them are about *a document*, and with a window per document the focused
/// window is which one. Sending to every window would export every open plot
/// on one ⌘E.
pub const EVENT_MENU: &str = "menu-action";

/// Build the app and run it until it exits.
pub fn run() {
    reattach_console();

    // Windows and Linux hand an associated document over as an argument.
    // Collected before the builder so `setup` can open windows for it.
    let launch_paths = paths_from_args(std::env::args_os().skip(1), std::env::current_dir().ok());

    let app = tauri::Builder::default()
        // First, as this plugin requires: a second launch has to be
        // intercepted before anything else in the process gets going.
        .plugin(tauri_plugin_single_instance::init(|app, argv, cwd| {
            let paths = paths_from_args(argv.into_iter().skip(1), Some(PathBuf::from(cwd)));
            deliver(app, paths);
        }))
        .plugin(tauri_plugin_dialog::init())
        .manage(WindowMap::default())
        .manage(PendingOpens::default())
        .manage(DirtyTabs::default())
        .manage(Quitting::default())
        .setup(move |app| {
            let handle = app.handle().clone();
            app.manage(Render::new(render::spawn(handle)));

            let menu = build_menu(app.handle())?;
            app.set_menu(menu)?;
            app.on_menu_event(|app, event| dispatch_menu(app, event.id().0.as_str()));

            // Windows are created here rather than declared in
            // `tauri.conf.json`: there is one per document and the count is
            // not known until the arguments have been read.
            //
            // One is opened **synchronously and unconditionally**, because
            // reading a document is not instant and the event loop exits the
            // moment it finds itself with no windows — so deferring this to
            // the task below is enough to make the app start and immediately
            // stop. It opens empty and `deliver` fills it, which is the same
            // path File ▸ Open from a blank window takes.
            windows::open_window(app.handle(), None);

            // Arguments first, then anything an Apple Event delivered before
            // this hook ran — which on a first launch by double-click is the
            // document the user actually asked for.
            let mut opening = launch_paths.clone();
            opening.extend(app.state::<PendingOpens>().drain());
            deliver(app.handle(), opening);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::attach,
            commands::open_dialog,
            commands::open_paths,
            commands::render_frame,
            commands::set_dark,
            commands::export_document,
            commands::export_all_documents,
            commands::copy_plot,
            commands::drag_plot,
            commands::resize_window_by,
            commands::get_theme,
            commands::get_labels,
            commands::list_scopes,
            commands::scope_rect,
            commands::label_slots,
            commands::label_edit_begin,
            commands::label_edit_op,
            commands::label_edit_end,
            commands::pick_image,
            commands::list_fonts,
            commands::font_info,
            commands::set_theme,
            commands::list_themes,
            commands::apply_theme,
            commands::apply_theme_to_all,
            commands::revert_to_original,
            commands::remove_theme_part,
            commands::theme_info,
            commands::import_theme,
            commands::export_theme,
            commands::get_adjustments_yaml,
            commands::apply_adjustments_yaml,
            commands::theme_yaml_schema,
            commands::set_labels,
            commands::pick_theme_element,
            commands::interact,
            commands::save_document,
            commands::cancel_quit,
            commands::quit_if_clean,
        ])
        .build(tauri::generate_context!())
        .expect("the app could not be built from tauri.conf.json");

    app.run(|app, event| match event {
        // Launch Services sends an Apple Event rather than an argument, so
        // this is the only route a Finder double-click takes. The variant
        // itself exists on macOS and iOS alone, so the arm has to be gated or
        // no other platform compiles. Only reachable in a bundled build.
        #[cfg(target_os = "macos")]
        tauri::RunEvent::Opened { urls } => {
            let paths = urls
                .iter()
                .filter_map(|url| url.to_file_path().ok())
                .collect::<Vec<_>>();
            deliver(app, paths);
        }
        tauri::RunEvent::ExitRequested { .. } => {
            // Remember the quit: a dirty window holding its close aborts it,
            // and the save sheet's answer resumes or stands it down (see
            // `windows::Quitting`). The render thread is *not* shut down here
            // — if a sheet cancels the quit the app keeps running and needs
            // it — so Shutdown goes out on Exit instead, which only fires
            // once the quit truly happens.
            app.state::<Quitting>().begin();
        }
        tauri::RunEvent::Exit => {
            drag::cleanup();
            if let Some(render) = app.try_state::<Render>() {
                let _ = render.send(Request::Shutdown);
            }
        }
        _ => {}
    });
}

/// Put a Windows release build back in touch with the console that launched
/// it, when tracing was asked for.
///
/// A release build sets `windows_subsystem = "windows"` so double-clicking the
/// app does not open a console behind it. The cost is that it starts with no
/// usable standard output either, and every `HEPHAESTUS_VIEWER_TRACE` line
/// goes nowhere — which is what made the one open measurement in this crate
/// obtainable in debug builds only. Attaching to the launching shell's console
/// and pointing the standard handles at it gets the timings back without
/// giving a double-clicked app a terminal, since a process started from
/// Explorer has no parent console to attach to and this quietly does nothing.
#[cfg(windows)]
fn reattach_console() {
    use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Console::{
        AttachConsole, SetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
    };

    if std::env::var_os("HEPHAESTUS_VIEWER_TRACE").is_none() {
        return;
    }

    // SAFETY: every call below takes only values from the crate above, and
    // each reports failure in its return value rather than by any other
    // effect — so a process with no parent console simply leaves early.
    unsafe {
        if AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
            return;
        }
        // The attach alone leaves the standard handles as the subsystem left
        // them, so they have to be aimed at the console explicitly. `CONOUT$`
        // names it whatever the shell redirected.
        let name = [
            b'C' as u16,
            b'O' as u16,
            b'N' as u16,
            b'O' as u16,
            b'U' as u16,
            b'T' as u16,
            b'$' as u16,
            0,
        ];
        let console = CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        );
        if console == INVALID_HANDLE_VALUE {
            return;
        }
        SetStdHandle(STD_OUTPUT_HANDLE, console);
        SetStdHandle(STD_ERROR_HANDLE, console);
    }
}

/// Nothing to do: every other platform keeps the streams it was started with.
#[cfg(not(windows))]
fn reattach_console() {}

/// Open `paths`, each in its own window.
///
/// Used for every route that does not come from a window — an argument, a
/// second launch, a double-click in Finder. An empty window is reused if there
/// is one, so launching with a document does not leave a blank window beside
/// it.
fn deliver<R: Runtime>(app: &AppHandle<R>, paths: Vec<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    // The render thread is started in `setup`, and a double-click's Apple
    // Event arrives before that — so anything this early is held and opened by
    // the drain at the end of `setup`. `try_state` rather than `state`
    // throughout: the panicking form inside a spawned task is how the document
    // went missing without a word.
    if app.try_state::<Render>().is_none() {
        app.state::<PendingOpens>().queue(paths);
        return;
    }

    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let Some(render) = app.try_state::<Render>() else {
            return;
        };
        let outcome = render.ask(|reply| Request::Open { paths, reply }).await;
        match outcome {
            Ok(outcome) => {
                let vacant = vacant_label(&app);
                windows::present(&app, vacant.as_deref(), &outcome.opened);
                for failure in &outcome.failed {
                    eprintln!("hephaestus-viewer: {}", failure.message);
                }
            }
            Err(error) => eprintln!("hephaestus-viewer: {error}"),
        }
    });
}

/// An open window showing nothing, if there is one.
fn vacant_label<R: Runtime>(app: &AppHandle<R>) -> Option<String> {
    let map = app.state::<WindowMap>();
    app.webview_windows()
        .keys()
        .find(|label| map.is_vacant(label))
        .cloned()
}

/// The window the user is looking at.
fn focused_label<R: Runtime>(app: &AppHandle<R>) -> Option<String> {
    app.webview_windows()
        .iter()
        .find(|(_, window)| window.is_focused().unwrap_or(false))
        .map(|(label, _)| label.clone())
}

/// Act on a menu item, or hand it to the focused window.
///
/// The two that open a window are Rust's to do; everything else is about the
/// document somebody is looking at, so it goes to that window alone.
fn dispatch_menu<R: Runtime>(app: &AppHandle<R>, id: &str) {
    if id == "new-window" {
        windows::open_window(app, None);
        return;
    }
    if id == "quit" {
        // The quit must go through us, on every platform: tao implements no
        // `applicationShouldTerminate`, so a macOS terminate — the platform's
        // own Quit item, ⌘Q — emits no `ExitRequested` and nobody would ever
        // learn a quit was asking, and elsewhere the predefined Quit exits
        // without a `CloseRequested` per window, so no dirty window would get
        // to ask. Ours is a plain item instead: remember the quit, then close
        // every window. The dirty ones hold their close and put up their
        // sheets, whose answers (`quit_if_clean`) let the quit through once
        // no dirty document remains; with nothing dirty, the last window's
        // destruction exits on its own. One gap stays: quitting from the
        // Dock menu is still AppKit's own terminate.
        app.state::<Quitting>().begin();
        let labels: Vec<String> = app.webview_windows().keys().cloned().collect();
        for label in labels {
            if let Some(window) = app.get_webview_window(&label) {
                let _ = window.close();
            }
        }
        return;
    }
    if let Some(label) = focused_label(app) {
        let _ = app.emit_to(label, EVENT_MENU, id);
    }
}

/// Absolute paths from a command line, resolved against `cwd`.
///
/// A file association passes a path that may be relative to wherever the
/// launcher happened to be, and a second launch's `cwd` is not this process's.
fn paths_from_args<A>(args: A, cwd: Option<PathBuf>) -> Vec<PathBuf>
where
    A: IntoIterator,
    A::Item: Into<std::ffi::OsString>,
{
    args.into_iter()
        .map(|arg| PathBuf::from(arg.into()))
        // Anything starting with a dash is a flag rather than a document;
        // macOS in particular passes `-psn_…` to a bundled app.
        .filter(|path| !path.to_string_lossy().starts_with('-'))
        .map(|path| resolve(path, cwd.as_deref()))
        .collect()
}

/// Make `path` absolute against `cwd` if it is not already.
fn resolve(path: PathBuf, cwd: Option<&Path>) -> PathBuf {
    if path.is_absolute() {
        return path;
    }
    match cwd {
        Some(cwd) => cwd.join(path),
        None => path,
    }
}

/// What the About panel shows: the bundle's own icon, the product name,
/// the crate's version with the build's commit as the build number, and
/// the copyright line. The fields macOS's panel has no slot for —
/// authors, comments, website — are left unset rather than written for
/// the other platforms' panels alone.
#[cfg(target_os = "macos")]
fn about_metadata<R: Runtime>(app: &AppHandle<R>) -> tauri::menu::AboutMetadata<'_> {
    let name = app
        .config()
        .product_name
        .clone()
        .unwrap_or_else(|| app.package_info().name.to_string());
    tauri::menu::AboutMetadata {
        name: Some(name),
        version: Some(app.package_info().version.to_string()),
        short_version: option_env!("HEPHAESTUS_GIT_HASH").map(str::to_string),
        copyright: Some("Copyright © 2026 Posit Software, PBC".to_string()),
        credits: Some(app.package_info().description.to_string()),
        // The About panel shows the icon at 256 px, and the window icon
        // tops out at 128 — embed the @2x master rather than upscale.
        icon: tauri::image::Image::from_bytes(include_bytes!("../icons/128x128@2x.png")).ok(),
        ..Default::default()
    }
}

/// The application menu.
///
/// Every item the frontend owns carries an id it recognizes; the rest are the
/// platform's own, so Close Window and the Edit items behave the way the OS
/// provides them rather than being reimplemented. Quit is the exception: it is
/// ours everywhere, because the platform's skips the unsaved-changes check.
/// **⌘W is the platform's Close Window** rather than an item of ours: with a
/// window per document, closing the window *is* closing the document, and
/// letting AppKit do it is what makes it behave correctly for a tab in a group.
fn build_menu<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<Menu<R>> {
    let new_window = MenuItem::with_id(app, "new-window", "New Window", true, Some("CmdOrCtrl+N"))?;
    let open = MenuItem::with_id(app, "open", "Open…", true, Some("CmdOrCtrl+O"))?;
    let save = MenuItem::with_id(app, "save", "Save", true, Some("CmdOrCtrl+S"))?;
    let export = MenuItem::with_id(app, "export", "Export…", true, Some("CmdOrCtrl+E"))?;
    let export_all = MenuItem::with_id(
        app,
        "export-all",
        "Export All…",
        true,
        Some("CmdOrCtrl+Shift+E"),
    )?;
    let toggle_dark = MenuItem::with_id(
        app,
        "toggle-dark",
        "Invert Theme",
        true,
        Some("CmdOrCtrl+Shift+I"),
    )?;
    // The one app-wide edit: the theme the focused window is showing —
    // base, layered parts and provenance — becomes every open document's.
    let apply_theme_all = MenuItem::with_id(
        app,
        "apply-theme-all",
        "Apply Theme to All",
        true,
        Some("CmdOrCtrl+Shift+T"),
    )?;
    // The escape hatch: everything the document carries back to what
    // the file held when it was last read.
    let revert_to_original = MenuItem::with_id(
        app,
        "revert-to-original",
        "Revert to Original",
        true,
        Some("CmdOrCtrl+Shift+R"),
    )?;
    let toggle_theme_panel = MenuItem::with_id(
        app,
        "toggle-theme-panel",
        "Theme Editor",
        true,
        Some("CmdOrCtrl+J"),
    )?;
    let toggle_label_panel = MenuItem::with_id(
        app,
        "toggle-label-panel",
        "Label Editor",
        true,
        Some("CmdOrCtrl+L"),
    )?;
    // Copy Plot sits beside the platform's own Copy, which stays for text
    // selection; Shift distinguishes the two.
    let copy_plot = MenuItem::with_id(
        app,
        "copy-plot",
        "Copy Plot",
        true,
        Some("CmdOrCtrl+Shift+C"),
    )?;
    // Set Window Size makes a copy or drag deterministic: the payloads are
    // rendered at the view's size, so dialing the canvas to an exact size
    // dials them to an exact size.
    let resize_window = MenuItem::with_id(
        app,
        "resize-window",
        "Set Window Size…",
        true,
        Some("CmdOrCtrl+Shift+D"),
    )?;
    // Undo and Redo are the platform's own wherever it has them. On macOS
    // they go to the first responder, which is how a focused text field or
    // the YAML editor undoes its own typing; ⌘Z anywhere else is claimed by
    // `ui/app.js` before the menu sees it and becomes the theme panel's. On
    // Windows the native items synthesize the keystroke into the webview,
    // where the same routing applies. GTK has no native undo, so there the
    // items are ours and the frontend decides between field and tree.
    #[cfg(not(target_os = "linux"))]
    let (undo, redo) = (
        PredefinedMenuItem::undo(app, None)?,
        PredefinedMenuItem::redo(app, None)?,
    );
    #[cfg(target_os = "linux")]
    let (undo, redo) = (
        MenuItem::with_id(app, "undo", "Undo", true, Some("CmdOrCtrl+Z"))?,
        MenuItem::with_id(app, "redo", "Redo", true, Some("CmdOrCtrl+Shift+Z"))?,
    );

    let file = Submenu::with_items(
        app,
        "File",
        true,
        &[
            &new_window,
            &open,
            &PredefinedMenuItem::separator(app)?,
            &save,
            &export,
            &export_all,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::close_window(app, None)?,
            // Ours, as on macOS: the platform's own Quit exits without a
            // `CloseRequested` per window, which skips the unsaved-changes
            // sheet. No accelerator — off macOS one would not fire anyway.
            #[cfg(not(target_os = "macos"))]
            &MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?,
        ],
    )?;

    let view = Submenu::with_items(
        app,
        "View",
        true,
        &[
            &toggle_dark,
            &toggle_theme_panel,
            &toggle_label_panel,
            &PredefinedMenuItem::separator(app)?,
            &resize_window,
        ],
    )?;

    let edit = Submenu::with_items(
        app,
        "Edit",
        true,
        &[
            &undo,
            &redo,
            // The theme tree's history by name, for the mouse: on macOS a
            // native Undo with no field focused has nothing of the
            // webview's to undo, and only the keyboard reaches the tree.
            // No accelerator — ⌘Z is the native item's.
            #[cfg(target_os = "macos")]
            &MenuItem::with_id(app, "undo", "Undo Theme Edit", true, None::<&str>)?,
            #[cfg(target_os = "macos")]
            &MenuItem::with_id(app, "redo", "Redo Theme Edit", true, None::<&str>)?,
            &PredefinedMenuItem::separator(app)?,
            // Cut, Copy and Paste are the only route a ⌘X / ⌘V has into a
            // text field on macOS, where WebKit edits through the menu's
            // actions rather than the keystroke.
            &PredefinedMenuItem::cut(app, None)?,
            &PredefinedMenuItem::copy(app, None)?,
            &PredefinedMenuItem::paste(app, None)?,
            &copy_plot,
            &PredefinedMenuItem::select_all(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &apply_theme_all,
            &revert_to_original,
        ],
    )?;

    // AppKit adds its own tab items — Show All Tabs, Merge All Windows — to
    // the Window menu when a window carries a tabbing identifier.
    let window = Submenu::with_items(
        app,
        "Window",
        true,
        &[
            &PredefinedMenuItem::minimize(app, None)?,
            &PredefinedMenuItem::maximize(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::close_window(app, None)?,
        ],
    )?;

    Menu::with_items(
        app,
        &[
            #[cfg(target_os = "macos")]
            &Submenu::with_items(
                app,
                app.package_info().name.clone(),
                true,
                &[
                    &PredefinedMenuItem::about(
                        app,
                        Some("About HEP Editor"),
                        Some(about_metadata(app)),
                    )?,
                    &PredefinedMenuItem::separator(app)?,
                    &PredefinedMenuItem::services(app, None)?,
                    &PredefinedMenuItem::separator(app)?,
                    &PredefinedMenuItem::hide(app, None)?,
                    &PredefinedMenuItem::hide_others(app, None)?,
                    &PredefinedMenuItem::separator(app)?,
                    // Not the platform's own Quit item: a terminate reaches
                    // nobody here (see dispatch_menu's "quit" arm), so the
                    // item is ours and the OS only lends it the shortcut.
                    &MenuItem::with_id(app, "quit", "Quit", true, Some("CmdOrCtrl+Q"))?,
                ],
            )?,
            &file,
            &edit,
            &view,
            &window,
        ],
    )
}
