//! Process listing and termination. Never exposes command lines.
use std::io;

use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, QueryFullProcessImageNameW,
    TerminateProcess,
};
use windows::core::PWSTR;

use crate::job::Owned;

pub struct ProcInfo {
    pub pid: u32,
    /// Full image path when readable, else the executable file name.
    pub exe: String,
    pub memory_kb: Option<u64>,
}

fn open(pid: u32, access: windows::Win32::System::Threading::PROCESS_ACCESS_RIGHTS) -> Option<Owned> {
    // SAFETY: plain open by id; the handle is owned by `Owned`.
    unsafe { OpenProcess(access, false, pid) }.ok().map(Owned)
}

pub fn list() -> io::Result<Vec<ProcInfo>> {
    // SAFETY: snapshot handle is owned and closed by `Owned`.
    let snap = Owned(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }.map_err(io::Error::other)?);
    let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    let mut out = Vec::new();
    // SAFETY: `e.dwSize` is set; `e` outlives the calls.
    let mut ok = unsafe { Process32FirstW(snap.0, &mut e) }.is_ok();
    while ok {
        let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
        let mut exe = String::from_utf16_lossy(&e.szExeFile[..n]);
        let mut memory_kb = None;
        if let Some(h) = open(e.th32ProcessID, PROCESS_QUERY_LIMITED_INFORMATION) {
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            // SAFETY: valid handle; buffer and its length are passed together.
            if unsafe { QueryFullProcessImageNameW(h.0, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) }.is_ok() {
                exe = String::from_utf16_lossy(&buf[..len as usize]);
            }
            let mut c = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
            // SAFETY: valid handle; `c.cb` matches the struct size.
            if unsafe { GetProcessMemoryInfo(h.0, &mut c, c.cb) }.is_ok() {
                memory_kb = Some(c.WorkingSetSize as u64 / 1024);
            }
        }
        out.push(ProcInfo { pid: e.th32ProcessID, exe, memory_kb });
        // SAFETY: same as Process32FirstW.
        ok = unsafe { Process32NextW(snap.0, &mut e) }.is_ok();
    }
    Ok(out)
}

/// Terminate a process. Errors carry the OS code (5 = access denied, 87 = no such pid).
pub fn kill(pid: u32) -> io::Result<()> {
    let h = unsafe { OpenProcess(PROCESS_TERMINATE, false, pid) }.map(Owned).map_err(|e| io::Error::from_raw_os_error(e.code().0 & 0xFFFF))?;
    // SAFETY: valid handle with TERMINATE access.
    unsafe { TerminateProcess(h.0, 1) }.map_err(|e| io::Error::from_raw_os_error(e.code().0 & 0xFFFF))
}
