//! The `IPreviewHandler`: what a `.hep` looks like in Explorer's Preview Pane
//! (Alt+P).
//!
//! **This is the one shell integration in the repo that can reflow.** Unlike
//! Quick Look's data-based reply, which is a fixed-size document handed over
//! once, a preview handler is given an `HWND` and told when its rectangle
//! changes — so the plot can be re-solved at the new size, which is the whole
//! point of shipping a document rather than a picture. See
//! `../hephaestus-quicklook/AGENTS.md` for why macOS cannot do this.
//!
//! Runs in `prevhost.exe` rather than in Explorer, which is what the `AppID`
//! on the class registration arranges. A crash therefore costs a preview.

use std::cell::RefCell;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Mutex, PoisonError};

use windows::core::{implement, IUnknown, Interface, Ref, Result, BOOL, GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::{
    COLORREF, ERROR_CLASS_ALREADY_EXISTS, E_FAIL, E_INVALIDARG, E_NOTIMPL, E_POINTER, HINSTANCE,
    HWND, LPARAM, LRESULT, RECT, S_FALSE, S_OK, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, InvalidateRect,
    SetDIBitsToDevice, DIB_RGB_COLORS, HBRUSH, PAINTSTRUCT,
};
use windows::Win32::System::Com::IStream;
use windows::Win32::System::Ole::{
    IObjectWithSite, IObjectWithSite_Impl, IOleWindow, IOleWindow_Impl,
};
use windows::Win32::UI::Shell::PropertiesSystem::{
    IInitializeWithStream, IInitializeWithStream_Impl,
};
use windows::Win32::UI::Shell::{IPreviewHandler, IPreviewHandlerFrame, IPreviewHandler_Impl};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetWindowLongPtrW, IsWindow,
    MoveWindow, RegisterClassExW, SetParent, SetWindowLongPtrW, UnregisterClassW, CS_HREDRAW,
    CS_VREDRAW, GWLP_USERDATA, MSG, WINDOW_EX_STYLE, WM_ERASEBKGND, WM_PAINT, WNDCLASSEXW,
    WS_CHILD, WS_VISIBLE,
};

use crate::diagnostics::diag;
use crate::{bitmap, guard, stream};

/// Window class the pane's child window belongs to.
const CLASS_NAME: PCWSTR = windows::core::w!("HephaestusPreviewPane");

/// Pixels of margin around the plot inside the pane.
const MARGIN: i32 = 8;

/// Live windows of [`CLASS_NAME`].
///
/// The class is registered with the first and unregistered with the last. A
/// class outlives the DLL that registered it unless unregistered, and one left
/// behind names a window procedure at an address that is no longer code once
/// COM unloads us.
static WINDOWS: Mutex<usize> = Mutex::new(0);

/// What the window procedure needs, separate from the COM object so a raw
/// pointer to it can live in the window's user data.
#[derive(Default)]
struct Pane {
    /// BGRA, top-down, ready for `SetDIBitsToDevice`.
    pixels: Vec<u8>,
    width: u32,
    height: u32,
    /// Painted around the plot, so the pane matches the document rather than
    /// showing the shell's default gray behind a centered picture.
    background: COLORREF,
}

/// The child window the preview draws into, destroyed when dropped.
///
/// Owning it this way is what makes the window's user-data pointer safe: the
/// handler drops this before the [`Pane`] it points at, on every path —
/// `Unload`, or a host releasing the handler without ever calling it.
struct PaneWindow {
    handle: HWND,
    /// The user data this window was given, so a destroyed window whose handle
    /// has been reused by somebody else's is recognized and left alone.
    pane: *const Pane,
}

impl PaneWindow {
    /// Create a visible child of `parent` covering `bounds`, drawing `pane`.
    fn create(parent: HWND, bounds: RECT, pane: *const Pane) -> Result<Self> {
        let instance = acquire_class()?;
        // SAFETY: a child of a window the host supplied, with a class
        // registered above against this DLL's own instance.
        let created = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                CLASS_NAME,
                PCWSTR::null(),
                WS_CHILD | WS_VISIBLE,
                bounds.left,
                bounds.top,
                bounds.right - bounds.left,
                bounds.bottom - bounds.top,
                Some(parent),
                None,
                Some(instance),
                None,
            )
        };
        let handle = match created {
            Ok(handle) => handle,
            Err(error) => {
                release_class();
                return Err(error);
            }
        };
        // The window procedure reaches the pixels through this pointer. The
        // `Box` holding the pane keeps the address stable, and `Drop` below
        // clears it before the window or the pane goes away.
        // SAFETY: the window was just created by this thread.
        unsafe {
            SetWindowLongPtrW(handle, GWLP_USERDATA, pane as isize);
        }
        Ok(Self { handle, pane })
    }
}

impl Drop for PaneWindow {
    fn drop(&mut self) {
        // SAFETY: `IsWindow` accepts any handle, and the user-data check means
        // only a window this object created is touched. The parent may already
        // have taken it down with itself, in which case there is nothing to do
        // but give up the class reference.
        unsafe {
            if IsWindow(Some(self.handle)).as_bool()
                && GetWindowLongPtrW(self.handle, GWLP_USERDATA) == self.pane as isize
            {
                SetWindowLongPtrW(self.handle, GWLP_USERDATA, 0);
                let _ = DestroyWindow(self.handle);
            }
        }
        release_class();
    }
}

#[implement(IPreviewHandler, IInitializeWithStream, IObjectWithSite, IOleWindow)]
pub struct PreviewHandler {
    document: RefCell<Option<Vec<u8>>>,
    /// Kept across resizes: acquiring an adapter is most of the cost, and this
    /// re-renders on every `SetRect`.
    renderer: RefCell<Option<hephaestus_thumbnailer::Renderer>>,
    parent: RefCell<HWND>,
    bounds: RefCell<RECT>,
    window: RefCell<Option<PaneWindow>>,
    /// Boxed so its address is stable while the window holds it.
    pane: RefCell<Box<Pane>>,
    /// Whatever the host handed to `SetSite`, returned from `GetSite`.
    site: RefCell<Option<IUnknown>>,
    /// The site's `IPreviewHandlerFrame`, when it has one: where keystrokes
    /// this handler does not use are sent back to.
    frame: RefCell<Option<IPreviewHandlerFrame>>,
    /// Counts this object toward `DllCanUnloadNow` for exactly its lifetime.
    _live: crate::Live,
}

impl PreviewHandler {
    /// A handler with no document and no window yet, counted as a live
    /// object.
    pub(crate) fn new() -> Self {
        Self {
            document: RefCell::new(None),
            renderer: RefCell::new(None),
            parent: RefCell::new(HWND::default()),
            bounds: RefCell::new(RECT::default()),
            window: RefCell::new(None),
            pane: RefCell::new(Box::new(Pane::default())),
            site: RefCell::new(None),
            frame: RefCell::new(None),
            _live: crate::Live::new(),
        }
    }
}

impl Drop for PreviewHandler {
    fn drop(&mut self) {
        // The window goes first, whatever order the fields are declared in:
        // its user data points into `pane`, and a host may release this
        // object without calling `Unload`.
        drop(self.window.get_mut().take());
    }
}

impl IInitializeWithStream_Impl for PreviewHandler_Impl {
    fn Initialize(&self, source: Ref<'_, IStream>, _mode: u32) -> Result<()> {
        guard(|| {
            let bytes = stream::read_all(source.ok()?)?;
            diag!("preview: initialized with {} bytes", bytes.len());
            *self.document.borrow_mut() = Some(bytes);
            Ok(())
        })
    }
}

impl IObjectWithSite_Impl for PreviewHandler_Impl {
    fn SetSite(&self, site: Ref<'_, IUnknown>) -> Result<()> {
        guard(|| {
            let site = site.cloned();
            let frame = site
                .as_ref()
                .and_then(|site| site.cast::<IPreviewHandlerFrame>().ok());
            diag!(
                "preview: SetSite ({}, frame: {})",
                if site.is_some() { "set" } else { "cleared" },
                frame.is_some()
            );
            // Swapped out first and released after, so a site whose release
            // calls back into this object finds no borrow outstanding.
            let previous = (self.site.replace(site), self.frame.replace(frame));
            drop(previous);
            Ok(())
        })
    }

    fn GetSite(&self, iid: *const GUID, site: *mut *mut core::ffi::c_void) -> Result<()> {
        guard(|| {
            if site.is_null() {
                return Err(E_POINTER.into());
            }
            // SAFETY: null-checked; the caller owns the slot.
            unsafe { *site = std::ptr::null_mut() };
            if iid.is_null() {
                return Err(E_INVALIDARG.into());
            }
            let Some(current) = self.site.borrow().clone() else {
                // The documented answer when no site has been set.
                return Err(E_FAIL.into());
            };
            // SAFETY: `iid` is null-checked and `site` is the caller's slot.
            unsafe { current.query(iid, site).ok() }
        })
    }
}

impl IOleWindow_Impl for PreviewHandler_Impl {
    fn GetWindow(&self) -> Result<HWND> {
        guard(|| {
            let parent = *self.parent.borrow();
            if parent.is_invalid() {
                return Err(E_FAIL.into());
            }
            Ok(parent)
        })
    }

    fn ContextSensitiveHelp(&self, _enter: BOOL) -> Result<()> {
        guard(|| Err(E_NOTIMPL.into()))
    }
}

impl IPreviewHandler_Impl for PreviewHandler_Impl {
    fn SetWindow(&self, parent: HWND, bounds: *const RECT) -> Result<()> {
        guard(|| {
            if bounds.is_null() {
                return Err(E_INVALIDARG.into());
            }
            let previous = self.parent.replace(parent);
            // SAFETY: null-checked above.
            *self.bounds.borrow_mut() = unsafe { *bounds };
            // The host may move the preview into a different window at any
            // point, and the child window has to follow it there.
            if previous != parent {
                let handle = self.window_handle();
                if let Some(handle) = handle {
                    diag!("preview: re-parenting to a new host window");
                    // SAFETY: a live child window this object created.
                    if unsafe { SetParent(handle, Some(parent)) }.is_err() {
                        // Gone with its old parent, most likely. A fresh one
                        // in the new parent is the same picture.
                        let stale = self.window.borrow_mut().take();
                        drop(stale);
                        self.ensure_window()?;
                        self.redraw();
                    }
                }
            }
            self.reposition();
            Ok(())
        })
    }

    fn SetRect(&self, bounds: *const RECT) -> Result<()> {
        guard(|| {
            if bounds.is_null() {
                return Err(E_INVALIDARG.into());
            }
            // SAFETY: null-checked above.
            *self.bounds.borrow_mut() = unsafe { *bounds };
            self.reposition();
            // The size changed, so the layout is stale — this is the call that
            // makes the preview reflow rather than scale.
            self.redraw();
            Ok(())
        })
    }

    fn DoPreview(&self) -> Result<()> {
        guard(|| {
            diag!("preview: DoPreview");
            if self.document.borrow().is_none() {
                diag!("preview: no document — Initialize was never called");
                return Err(E_FAIL.into());
            }
            self.ensure_window()?;
            self.redraw();
            Ok(())
        })
    }

    fn Unload(&self) -> Result<()> {
        guard(|| {
            // Taken out of the cell before it is dropped, since destroying the
            // window dispatches messages synchronously.
            let window = self.window.borrow_mut().take();
            drop(window);
            *self.document.borrow_mut() = None;
            *self.renderer.borrow_mut() = None;
            **self.pane.borrow_mut() = Pane::default();
            Ok(())
        })
    }

    fn SetFocus(&self) -> Result<()> {
        guard(|| {
            let Some(window) = self.window_handle() else {
                return Err(E_FAIL.into());
            };
            // SAFETY: a live child window.
            unsafe {
                let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(window));
            }
            Ok(())
        })
    }

    fn QueryFocus(&self) -> Result<HWND> {
        guard(|| {
            // SAFETY: no arguments, and a null result is a valid answer
            // meaning nothing in this thread has focus.
            Ok(unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() })
        })
    }

    fn TranslateAccelerator(&self, message: *const MSG) -> Result<()> {
        guard(|| {
            // Nothing here is interactive, so every accelerator belongs to the
            // host, and the contract is to offer it to the frame and pass its
            // answer on: `S_OK` if it was handled, `S_FALSE` if not. Cloned out
            // of the cell so a frame that calls back finds no borrow held.
            let frame = self.frame.borrow().clone();
            let code = match frame {
                // The raw vtable call rather than the wrapper, which folds
                // `S_FALSE` into `Ok` and would report every key as handled.
                // SAFETY: `message` is the host's, passed through unchanged.
                Some(frame) => unsafe {
                    (Interface::vtable(&frame).TranslateAccelerator)(
                        Interface::as_raw(&frame),
                        message,
                    )
                },
                None => S_FALSE,
            };
            success_code(code)
        })
    }
}

/// An `HRESULT` as a `Result`, keeping success codes other than `S_OK`.
///
/// They travel as an `Err` because that is the only way an `_Impl` method can
/// return one; the generated shim turns it back into the same `HRESULT`.
fn success_code(code: HRESULT) -> Result<()> {
    if code == S_OK {
        Ok(())
    } else {
        Err(code.into())
    }
}

impl PreviewHandler_Impl {
    /// Create the child window if it does not exist yet, or no longer does.
    fn ensure_window(&self) -> Result<()> {
        if self.window_handle().is_some() {
            return Ok(());
        }
        // A window the host destroyed along with its parent: forget it, so
        // its class reference is given back before a new one is taken.
        let stale = self.window.borrow_mut().take();
        drop(stale);

        let parent = *self.parent.borrow();
        if parent.is_invalid() {
            return Err(E_FAIL.into());
        }
        let bounds = *self.bounds.borrow();
        let pane: *const Pane = &mut **self.pane.borrow_mut();
        let window = PaneWindow::create(parent, bounds, pane)?;
        *self.window.borrow_mut() = Some(window);
        Ok(())
    }

    /// The child window, if there is one and it is still alive.
    fn window_handle(&self) -> Option<HWND> {
        let handle = self.window.borrow().as_ref().map(|window| window.handle)?;
        // SAFETY: `IsWindow` accepts any handle.
        unsafe { IsWindow(Some(handle)) }
            .as_bool()
            .then_some(handle)
    }

    /// Move the child window to the host's current rectangle.
    fn reposition(&self) {
        let Some(window) = self.window_handle() else {
            return;
        };
        let bounds = *self.bounds.borrow();
        // SAFETY: a live child window.
        unsafe {
            let _ = MoveWindow(
                window,
                bounds.left,
                bounds.top,
                bounds.right - bounds.left,
                bounds.bottom - bounds.top,
                true,
            );
        }
    }

    /// Re-render at the current size and ask for a repaint.
    ///
    /// Failure is deliberately silent: a preview that cannot be drawn should
    /// leave the pane in whatever state it was, not raise an error at the
    /// shell.
    fn redraw(&self) {
        let Some(window) = self.window_handle() else {
            return;
        };
        let bounds = *self.bounds.borrow();
        let width = (bounds.right - bounds.left - 2 * MARGIN).max(1) as u32;
        let height = (bounds.bottom - bounds.top - 2 * MARGIN).max(1) as u32;

        let borrowed = self.document.borrow();
        let Some(document) = borrowed.as_deref() else {
            return;
        };

        let mut renderer = self.renderer.borrow_mut();
        if renderer.is_none() {
            *renderer = hephaestus_thumbnailer::Renderer::new().ok();
        }
        let Some(renderer) = renderer.as_mut() else {
            diag!("preview: no GPU adapter — nothing will be drawn");
            return;
        };
        let rendered = match renderer.render_boxed(document, width, height) {
            Ok(rendered) => rendered,
            Err(error) => {
                diag!("preview: render failed at {width}x{height}: {error}");
                return;
            }
        };
        diag!(
            "preview: rendered {}x{} into a {width}x{height} pane",
            rendered.width,
            rendered.height
        );
        // `paint` reads `width * height * 4` bytes, so a buffer of any other
        // length is never handed to it.
        if bitmap::checked_len(rendered.width, rendered.height, &rendered.rgba).is_err() {
            diag!("preview: render returned a buffer that does not match its size");
            return;
        }
        let Some(corner) = rendered.rgba.get(..4) else {
            return;
        };

        {
            let mut pane = self.pane.borrow_mut();
            pane.pixels = bitmap::to_bgra(&rendered.rgba);
            pane.width = rendered.width;
            pane.height = rendered.height;
            // The plot's own paper color, read back from the corner pixel so
            // the margin matches whatever the document asked for.
            pane.background = COLORREF(
                u32::from(corner[0]) | (u32::from(corner[1]) << 8) | (u32::from(corner[2]) << 16),
            );
        }

        // SAFETY: a live child window.
        unsafe {
            let _ = InvalidateRect(Some(window), None, false);
        }
    }
}

/// Take a reference on the window class, registering it against this DLL's
/// own instance if nothing holds one yet, and return that instance.
fn acquire_class() -> Result<HINSTANCE> {
    let instance: HINSTANCE = crate::module()?.into();
    let mut count = WINDOWS.lock().unwrap_or_else(PoisonError::into_inner);
    if *count == 0 {
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        // SAFETY: `class` is fully initialized and names a procedure with the
        // right signature.
        if unsafe { RegisterClassExW(&class) } == 0 {
            let error = windows::core::Error::from_win32();
            // Already registered by this same module — a release whose
            // unregister failed — is a class that works.
            if error.code() != ERROR_CLASS_ALREADY_EXISTS.to_hresult() {
                return Err(error);
            }
        }
    }
    *count += 1;
    Ok(instance)
}

/// Give up a reference taken by [`acquire_class`], unregistering the class
/// with the last one.
fn release_class() {
    let mut count = WINDOWS.lock().unwrap_or_else(PoisonError::into_inner);
    *count = count.saturating_sub(1);
    if *count == 0 {
        if let Ok(module) = crate::module() {
            // SAFETY: a class this module registered. Failure — a window of it
            // somehow still alive — leaves it registered, which is harmless
            // while the DLL is loaded and retried with the next release.
            unsafe {
                let _ = UnregisterClassW(CLASS_NAME, Some(module.into()));
            }
        }
    }
}

/// Paints the pane, and nothing else.
unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // The host's message loop is on the other side of this call, so a panic
    // must stop here like at any COM entry point.
    catch_unwind(AssertUnwindSafe(|| match message {
        // Everything is painted below, so letting the shell erase first would
        // only flicker.
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            // SAFETY: called by the system for a window of this class.
            unsafe { paint(window) };
            LRESULT(0)
        }
        // SAFETY: the arguments are the system's, passed through unchanged.
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }))
    .unwrap_or(LRESULT(0))
}

/// Blit the last render, centered, with the plot's own color around it.
unsafe fn paint(window: HWND) {
    let pane = GetWindowLongPtrW(window, GWLP_USERDATA) as *const Pane;
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(window, &mut ps);

    if let Some(pane) = pane.as_ref() {
        if !pane.pixels.is_empty() {
            let brush: HBRUSH = CreateSolidBrush(pane.background);
            FillRect(hdc, &ps.rcPaint, brush);
            let _ = DeleteObject(brush.into());

            // Centered in the whole client area: `rcPaint` is only the part
            // being repainted, which on a partial repaint is somewhere else.
            let mut client = RECT::default();
            let _ = GetClientRect(window, &mut client);
            let client_width = (client.right - client.left).max(0);
            let client_height = (client.bottom - client.top).max(0);
            let x = ((client_width - pane.width as i32) / 2).max(0);
            let y = ((client_height - pane.height as i32) / 2).max(0);
            let info = bitmap::top_down_info(pane.width, pane.height);
            SetDIBitsToDevice(
                hdc,
                x,
                y,
                pane.width,
                pane.height,
                0,
                0,
                0,
                pane.height,
                pane.pixels.as_ptr().cast(),
                &info,
                DIB_RGB_COLORS,
            );
        }
    }

    let _ = EndPaint(window, &ps);
}
