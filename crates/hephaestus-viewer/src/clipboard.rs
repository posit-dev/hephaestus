//! Writing the copy payloads to the system clipboard, as parallel flavors.
//!
//! The pasteboard model on every platform negotiates *types, never sizes*:
//! the source publishes a set of flavors and the destination picks the one it
//! likes best. So a copy puts the same drawing up in several shapes at once
//! — PDF for Keynote and Illustrator, SVG for PowerPoint, and a PNG floor
//! anything that pastes images at all can take — and the destination's
//! choice is its own.
//!
//! Tauri's clipboard plugin writes a single flavor, which is why this module
//! is hand-rolled rather than a plugin call.

use crate::error::ViewerError;
use crate::render::export::ClipboardPayloads;

/// Put `payloads` on the clipboard, and report which flavors were offered,
/// for the toast.
///
/// The flavors are offered eagerly rather than lazily (promised flavors on
/// macOS, `WM_RENDERFORMAT` on Windows): the payloads are hundreds of
/// kilobytes and already rendered by the time this runs, so deferral would
/// buy nothing but a provider that has to outlive the copy.
pub fn write(payloads: &ClipboardPayloads) -> Result<Vec<&'static str>, ViewerError> {
    imp::write(payloads)
}

#[cfg(target_os = "macos")]
mod imp {
    use objc2_app_kit::NSPasteboard;
    use objc2_foundation::{NSData, NSString};

    use super::*;

    /// Flavor order is preference order on `NSPasteboard`: PDF first because
    /// the destinations that take it (Keynote, Illustrator) keep it vector,
    /// PNG last as the floor.
    pub fn write(payloads: &ClipboardPayloads) -> Result<Vec<&'static str>, ViewerError> {
        let pasteboard = NSPasteboard::generalPasteboard();
        pasteboard.clearContents();

        let mut offered = Vec::new();
        let declare = |uti: &str, bytes: &[u8]| -> Result<(), ViewerError> {
            let data = NSData::from_vec(bytes.to_vec());
            let kind = NSString::from_str(uti);
            if pasteboard.setData_forType(Some(&data), &kind) {
                Ok(())
            } else {
                Err(ViewerError::Rejected(format!(
                    "the pasteboard refused the {uti} flavor"
                )))
            }
        };

        declare("com.adobe.pdf", &payloads.pdf)?;
        offered.push("PDF");
        declare("public.svg-image", &payloads.svg)?;
        offered.push("SVG");
        if let Some(png) = &payloads.png {
            declare("public.png", png)?;
            offered.push("PNG");
        }
        Ok(offered)
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;

    use windows_sys::Win32::Foundation::{GetLastError, HANDLE};
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE,
    };

    use super::*;

    /// The registered format names Office writes and reads. `PNG` carries
    /// PNG file bytes; `image/svg+xml` carries SVG markup as UTF-8. Windows
    /// has no standard PDF clipboard format, so the PDF payload goes
    /// unoffered there.
    pub fn write(payloads: &ClipboardPayloads) -> Result<Vec<&'static str>, ViewerError> {
        // SAFETY: null hwnd associates the clipboard with the current task;
        // every call below reports failure in its return value.
        if unsafe { OpenClipboard(ptr::null_mut()) } == 0 {
            return Err(clipboard_error("open"));
        }
        let result = write_all(payloads);
        // SAFETY: the clipboard was opened above and is ours to close.
        unsafe { CloseClipboard() };
        result
    }

    fn write_all(payloads: &ClipboardPayloads) -> Result<Vec<&'static str>, ViewerError> {
        // SAFETY: the clipboard is open.
        if unsafe { EmptyClipboard() } == 0 {
            return Err(clipboard_error("empty"));
        }
        let mut offered = Vec::new();
        offer("image/svg+xml", &payloads.svg)?;
        offered.push("SVG");
        if let Some(png) = &payloads.png {
            offer("PNG", png)?;
            offered.push("PNG");
        }
        Ok(offered)
    }

    /// Copy `bytes` into a clipboard-owned global allocation under the
    /// registered format `name`.
    fn offer(name: &str, bytes: &[u8]) -> Result<(), ViewerError> {
        let wide: Vec<u16> = OsStr::new(name)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: `wide` is a valid NUL-terminated string.
        let format = unsafe { RegisterClipboardFormatW(wide.as_ptr()) };
        if format == 0 {
            return Err(clipboard_error("register a format with"));
        }

        // SAFETY: `bytes.len()` is the requested size, so the allocation is
        // large enough for the copy; the pointer is valid until unlocked.
        let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) };
        if handle.is_null() {
            return Err(clipboard_error("allocate"));
        }
        let locked = unsafe { GlobalLock(handle) };
        if locked.is_null() {
            return Err(clipboard_error("lock"));
        }
        unsafe {
            ptr::copy_nonoverlapping(bytes.as_ptr(), locked.cast(), bytes.len());
            GlobalUnlock(handle);
        }

        // SAFETY: ownership of the handle passes to the clipboard on success
        // — the deliberate leak on the error path is the documented contract,
        // since freeing a handle the system owns is the worse outcome.
        if unsafe { SetClipboardData(format, HANDLE(handle)) }.is_null() {
            return Err(clipboard_error("offer a flavor with"));
        }
        Ok(())
    }

    fn clipboard_error(step: &str) -> ViewerError {
        // SAFETY: called immediately after the failing call, on the same
        // thread, so the code still describes that call.
        let code = unsafe { GetLastError() };
        ViewerError::Rejected(format!("cannot {step} the clipboard (error {code})"))
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::*;

    /// GTK's clipboard requires ownership of a main-context source Tauri
    /// does not expose, so a Linux copy is declined rather than faked.
    pub fn write(_payloads: &ClipboardPayloads) -> Result<Vec<&'static str>, ViewerError> {
        Err(ViewerError::Rejected(
            "copying to the clipboard is not implemented on Linux".into(),
        ))
    }
}
