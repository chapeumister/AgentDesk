//! Clipboard text access. Another app may hold the clipboard, so opening retries.
use std::io;
use std::thread::sleep;
use std::time::Duration;

use windows::Win32::Foundation::{GetLastError, GlobalFree, HANDLE, HGLOBAL, HWND, SetLastError, WIN32_ERROR};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE};
use windows::core::w;

const CF_TEXT: u32 = 1;
const CF_OEMTEXT: u32 = 7;
const CF_UNICODETEXT: u32 = 13;
const CF_LOCALE: u32 = 16;

struct Open;
impl Open {
    fn new(owner: Option<HWND>) -> io::Result<Open> {
        let mut last = None;
        for _ in 0..20 {
            // SAFETY: owner is None or a live window; paired with CloseClipboard in Drop.
            match unsafe { OpenClipboard(owner) } {
                Ok(()) => return Ok(Open),
                Err(e) => last = Some(e),
            }
            sleep(Duration::from_millis(50));
        }
        Err(io::Error::other(format!("clipboard busy: {}", last.unwrap())))
    }
}
impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: we opened the clipboard in `new`. A close failure is not actionable.
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

/// Locked global memory, unlocked on drop.
struct Locked(HGLOBAL, *const u16);
impl Locked {
    fn new(g: HGLOBAL) -> io::Result<Locked> {
        // SAFETY: g is a valid movable global handle.
        let p = unsafe { GlobalLock(g) } as *const u16;
        if p.is_null() { Err(io::Error::last_os_error()) } else { Ok(Locked(g, p)) }
    }
}
impl Drop for Locked {
    fn drop(&mut self) {
        // SAFETY: locked in `new`; "failure" at lock count 0 is expected and ignorable.
        unsafe {
            let _ = GlobalUnlock(self.0);
        }
    }
}

/// Decode UTF-16 text from a block of `bytes` bytes: stops at the first NUL, or takes the
/// whole block when no terminator is present.
fn utf16_from(p: *const u16, bytes: usize) -> String {
    // SAFETY (caller): `p` is valid for `bytes` readable bytes.
    let units = unsafe { std::slice::from_raw_parts(p, bytes / 2) };
    let n = units.iter().position(|&c| c == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..n])
}

/// Current clipboard text, or `None` when it holds no text.
pub fn get_text() -> io::Result<Option<String>> {
    let _c = Open::new(None)?;
    // SAFETY: clipboard is open for the whole function; the read is bounded by GlobalSize.
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT).is_err() {
            return Ok(None);
        }
        let h = GetClipboardData(CF_UNICODETEXT).map_err(io::Error::other)?;
        let g = HGLOBAL(h.0);
        let size = GlobalSize(g);
        let lock = Locked::new(g)?;
        Ok(Some(utf16_from(lock.1, size)))
    }
}

/// True when the clipboard holds anything besides text (and its locale tag).
pub fn has_non_text_formats() -> io::Result<bool> {
    let _c = Open::new(None)?;
    let mut f = 0;
    loop {
        // SAFETY: clipboard is open. 0 means end of list OR failure; only GetLastError tells.
        f = unsafe {
            SetLastError(WIN32_ERROR(0));
            EnumClipboardFormats(f)
        };
        match f {
            0 => {
                // SAFETY: plain thread-local error read.
                let err = unsafe { GetLastError() };
                return if err.0 == 0 { Ok(false) } else { Err(io::Error::from_raw_os_error(err.0 as i32)) };
            }
            CF_TEXT | CF_OEMTEXT | CF_UNICODETEXT | CF_LOCALE => {}
            _ => return Ok(true),
        }
    }
}

/// Message-only window that owns the clipboard for one `set_text`.
struct Owner(HWND);
impl Owner {
    fn new() -> io::Result<Owner> {
        // SAFETY: predefined STATIC class, message-only parent, no extra data.
        unsafe {
            CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!(""), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, None, None)
        }
        .map(Owner)
        .map_err(io::Error::other)
    }
}
impl Drop for Owner {
    fn drop(&mut self) {
        // SAFETY: window created in `new` on this thread.
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

pub fn set_text(text: &str) -> io::Result<()> {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    // Build the block first so a failure leaves the user's clipboard untouched.
    // SAFETY: the allocation is written within its size; the lock is released before use.
    let g = unsafe {
        let g = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2).map_err(io::Error::other)?;
        match Locked::new(g) {
            Ok(l) => std::ptr::copy_nonoverlapping(wide.as_ptr(), l.1 as *mut u16, wide.len()),
            Err(e) => {
                let _ = GlobalFree(Some(g));
                return Err(e);
            }
        }
        g
    };
    let owner = Owner::new().inspect_err(|_| {
        // SAFETY: block not yet owned by the system.
        unsafe {
            let _ = GlobalFree(Some(g));
        }
    })?;
    let _c = Open::new(Some(owner.0)).inspect_err(|_| {
        // SAFETY: block not yet owned by the system.
        unsafe {
            let _ = GlobalFree(Some(g));
        }
    })?;
    // SAFETY: clipboard open with a valid owner; the system takes the block only on success.
    unsafe {
        if let Err(e) = EmptyClipboard() {
            let _ = GlobalFree(Some(g));
            return Err(io::Error::other(e));
        }
        if let Err(e) = SetClipboardData(CF_UNICODETEXT, Some(HANDLE(g.0))) {
            let _ = GlobalFree(Some(g));
            return Err(io::Error::other(e));
        }
    }
    Ok(())
}

/// Empty the clipboard.
pub fn clear() -> io::Result<()> {
    let owner = Owner::new()?;
    let _c = Open::new(Some(owner.0))?;
    // SAFETY: clipboard open with a valid owner.
    unsafe { EmptyClipboard() }.map_err(io::Error::other)
}
