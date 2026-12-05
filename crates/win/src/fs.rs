use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use windows::Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW};
use windows::core::PCWSTR;

fn wide(p: &OsStr) -> Vec<u16> {
    p.encode_wide().chain(std::iter::once(0)).collect()
}

/// Paths of MAX_PATH or more need the extended `\\?\` form for raw Win32 calls. Drive and UNC
/// paths are converted (after lexical normalisation); already-verbatim paths are left alone.
fn extended(p: &Path) -> PathBuf {
    let s = p.as_os_str().to_string_lossy();
    if s.encode_utf16().count() < 248 || s.starts_with(r"\\?\") {
        return p.to_path_buf();
    }
    let Ok(abs) = std::path::absolute(p) else { return p.to_path_buf() };
    let a = abs.to_string_lossy().into_owned();
    if let Some(unc) = a.strip_prefix(r"\\") {
        PathBuf::from(format!(r"\\?\UNC\{unc}"))
    } else {
        PathBuf::from(format!(r"\\?\{a}"))
    }
}

/// Move/rename without replacing. An existing destination yields `ErrorKind::AlreadyExists`
/// (ERROR_ALREADY_EXISTS / ERROR_FILE_EXISTS). Cross-volume moves fail with ERROR_NOT_SAME_DEVICE (17); nothing is ever copied.
pub fn move_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    let (f, t) = (wide(extended(from).as_os_str()), wide(extended(to).as_os_str()));
    // SAFETY: both buffers are NUL-terminated and outlive the call.
    unsafe { MoveFileExW(PCWSTR(f.as_ptr()), PCWSTR(t.as_ptr()), MOVE_FILE_FLAGS(0)) }
        .map_err(|e| io::Error::from_raw_os_error(e.code().0 & 0xFFFF))
}
