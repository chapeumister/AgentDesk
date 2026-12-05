use std::ffi::OsStr;
use std::io::{self, Read};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_PROCESS_ID_LIST, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation, QueryInformationJobObject,
    SetInformationJobObject, TerminateJobObject,
};
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
    WaitForSingleObject,
};

/// How long to wait for output pipes to reach EOF after the main process exits.
const READER_GRACE: Duration = Duration::from_secs(2);

/// Pipe write ends are inheritable only while `spawn` runs; serialize it so that
/// concurrent runs cannot inherit each other's pipe ends.
static SPAWN: Mutex<()> = Mutex::new(());

#[derive(Debug, Default)]
pub struct RunOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    /// Non-fatal real problems (read error, reader panic, wait/terminate failure).
    /// Captured output is still returned.
    pub read_error: Option<String>,
    /// The reader grace expired because a surviving background child still holds a pipe;
    /// output written after that point is not captured. Not an error.
    pub pipes_held_open: bool,
}

/// Owned handle, closed on drop.
pub(crate) struct Owned(pub(crate) HANDLE);
// SAFETY: kernel handles may be used from any thread.
unsafe impl Send for Owned {}
// SAFETY: the Win32 calls made on these handles are thread-safe.
unsafe impl Sync for Owned {}
impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: handle came from a Win32 call and is closed exactly once here.
        // A close failure is not actionable.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn w(e: windows::core::Error) -> io::Error {
    io::Error::other(e)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn new_job(kill_on_close: bool) -> io::Result<Owned> {
    // SAFETY: null attrs/name are allowed.
    let job = Owned(unsafe { CreateJobObjectW(None, None) }.map_err(w)?);
    if kill_on_close {
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `info` is a live struct of the size and class passed.
        unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        }
        .map_err(w)?;
    }
    Ok(job)
}

/// Resume the single initial thread of a process created with CREATE_SUSPENDED.
fn resume_main_thread(pid: u32) -> io::Result<()> {
    // SAFETY: snapshot handle is owned and closed by `Owned`.
    let snap = Owned(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) }.map_err(w)?);
    let mut e = THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..Default::default() };
    // SAFETY: `e.dwSize` is set; `e` outlives the calls.
    let mut ok = unsafe { Thread32First(snap.0, &mut e) }.is_ok();
    while ok {
        if e.th32OwnerProcessID == pid {
            // SAFETY: plain open by id; handle owned below.
            let t = Owned(unsafe { OpenThread(THREAD_SUSPEND_RESUME, false, e.th32ThreadID) }.map_err(w)?);
            // SAFETY: valid thread handle with SUSPEND_RESUME access.
            if unsafe { ResumeThread(t.0) } == u32::MAX {
                return Err(io::Error::last_os_error());
            }
            return Ok(());
        }
        // SAFETY: same as Thread32First.
        ok = unsafe { Thread32Next(snap.0, &mut e) }.is_ok();
    }
    Err(io::Error::other("main thread of suspended child not found"))
}

/// Wait (bounded) for a process we just tried to kill, then reap it. A process that will
/// not die is abandoned rather than blocking the caller.
fn reap(child: &mut std::process::Child, h: HANDLE) {
    // SAFETY: valid process handle owned by `child`.
    if unsafe { WaitForSingleObject(h, 5000) } == WAIT_OBJECT_0 {
        let _ = child.wait();
    }
}

#[derive(Default)]
struct Cap {
    buf: Vec<u8>,
    truncated: bool,
    err: Option<String>,
}

/// Reads to EOF, always draining the pipe but storing at most `max` bytes.
/// The receiver gets `()` at EOF/error; a disconnect without it means the thread panicked.
fn drain(mut r: impl Read + Send + 'static, max: usize) -> (Arc<Mutex<Cap>>, Receiver<()>) {
    let cap = Arc::new(Mutex::new(Cap::default()));
    let (tx, rx) = mpsc::channel();
    let c = cap.clone();
    thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        loop {
            match r.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    let mut g = lock(&c);
                    let room = max.saturating_sub(g.buf.len());
                    g.buf.extend_from_slice(&chunk[..n.min(room)]);
                    if n > room {
                        g.truncated = true;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    lock(&c).err = Some(e.to_string());
                    break;
                }
            }
        }
        // Receiver gone means the caller stopped waiting; nothing to report.
        let _ = tx.send(());
    });
    (cap, rx)
}

fn collect(name: &str, cap: &Mutex<Cap>, rx: &Receiver<()>, deadline: Instant, errs: &mut Vec<String>, held: &mut bool) -> (Vec<u8>, bool) {
    match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(()) => {}
        Err(RecvTimeoutError::Timeout) => *held = true,
        Err(RecvTimeoutError::Disconnected) => errs.push(format!("{name} reader thread panicked")),
    }
    let g = lock(cap);
    if let Some(e) = &g.err {
        errs.push(format!("{name} read error: {e}"));
    }
    (g.buf.clone(), g.truncated)
}

/// One Job Object (KILL_ON_JOB_CLOSE, no breakaway) around every process the agent's
/// shell creates. Dropping it kills everything still in it.
pub struct SessionJob(Owned);

impl SessionJob {
    pub fn new() -> io::Result<SessionJob> {
        Ok(SessionJob(new_job(true)?))
    }

    /// PIDs of processes currently in the session job (up to 256).
    pub fn process_ids(&self) -> io::Result<Vec<u32>> {
        // Header is two u32 then a usize array: word 0 = header, words 1.. = pids.
        let mut words = vec![0usize; 1 + 256];
        // SAFETY: buffer is large enough, aligned for usize, and its length is passed.
        unsafe {
            QueryInformationJobObject(
                Some(self.0.0),
                JobObjectBasicProcessIdList,
                words.as_mut_ptr().cast(),
                (words.len() * size_of::<usize>()) as u32,
                None,
            )
        }
        .map_err(w)?;
        // SAFETY: the kernel just filled the header at the start of the buffer.
        let n = unsafe { (*words.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>()).NumberOfProcessIdsInList } as usize;
        Ok(words[1..1 + n.min(256)].iter().map(|&p| p as u32).collect())
    }

    /// Run a command in the session job plus its own nested job. On timeout only that
    /// command's tree is killed. After a normal exit its children are left running.
    pub fn run(&self, cmd: &OsStr, args: &[&OsStr], cwd: Option<&Path>, timeout: Duration, max_bytes: usize) -> io::Result<RunOutput> {
        let cmd_job = new_job(false)?;
        let mut c = Command::new(cmd);
        c.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_SUSPENDED.0 | CREATE_NO_WINDOW.0);
        if let Some(d) = cwd {
            c.current_dir(d);
        }
        let mut child = {
            let _g = lock(&SPAWN);
            c.spawn()?
        };
        let h = HANDLE(child.as_raw_handle());
        // SAFETY: valid handles; the child is still suspended so nothing escapes the jobs.
        let started = unsafe { AssignProcessToJobObject(self.0.0, h) }
            .and_then(|_| unsafe { AssignProcessToJobObject(cmd_job.0, h) })
            .map_err(w)
            .and_then(|_| resume_main_thread(child.id()));
        if let Err(e) = started {
            let _ = child.kill(); // already failing; the original error is what matters
            reap(&mut child, h);
            return Err(e);
        }
        let (out_cap, out_rx) = drain(child.stdout.take().unwrap(), max_bytes);
        let (err_cap, err_rx) = drain(child.stderr.take().unwrap(), max_bytes);
        let mut errs = Vec::new();

        // SAFETY: valid process handle; timeout clamped below INFINITE.
        let r = unsafe { WaitForSingleObject(h, timeout.as_millis().min(u32::MAX as u128 - 1) as u32) };
        let timed_out = r == WAIT_TIMEOUT;
        if r != WAIT_OBJECT_0 && !timed_out {
            let e = io::Error::last_os_error();
            // SAFETY: valid job handle. Best effort before reporting the wait failure.
            let _ = unsafe { TerminateJobObject(cmd_job.0, 1) };
            reap(&mut child, h);
            return Err(e);
        }
        if timed_out {
            // SAFETY: valid job handle.
            if let Err(e) = unsafe { TerminateJobObject(cmd_job.0, 1) } {
                errs.push(format!("TerminateJobObject failed: {e}"));
                // Fall back to killing the main process so the wait below cannot hang.
                if let Err(e) = child.kill() {
                    errs.push(format!("kill fallback failed: {e}"));
                    // Both kills failed: do not wait forever for a process we could not stop.
                    // SAFETY: valid process handle.
                    if unsafe { WaitForSingleObject(h, 5000) } != WAIT_OBJECT_0 {
                        errs.push("process still running after failed termination".into());
                        let mut held = false;
                        let now = Instant::now();
                        let (stdout, stdout_truncated) = collect("stdout", &out_cap, &out_rx, now, &mut errs, &mut held);
                        let (stderr, stderr_truncated) = collect("stderr", &err_cap, &err_rx, now, &mut errs, &mut held);
                        return Ok(RunOutput {
                            stdout,
                            stderr,
                            exit_code: None,
                            timed_out: true,
                            stdout_truncated,
                            stderr_truncated,
                            read_error: Some(errs.join("; ")),
                            pipes_held_open: held,
                        });
                    }
                }
            }
        }
        let code = match child.wait() {
            Ok(s) => s.code(),
            Err(e) => {
                errs.push(format!("wait failed: {e}"));
                None
            }
        };
        let deadline = Instant::now() + READER_GRACE;
        let mut pipes_held_open = false;
        let (stdout, stdout_truncated) = collect("stdout", &out_cap, &out_rx, deadline, &mut errs, &mut pipes_held_open);
        let (stderr, stderr_truncated) = collect("stderr", &err_cap, &err_rx, deadline, &mut errs, &mut pipes_held_open);
        Ok(RunOutput {
            stdout,
            stderr,
            exit_code: if timed_out { None } else { code },
            timed_out,
            stdout_truncated,
            stderr_truncated,
            read_error: (!errs.is_empty()).then(|| errs.join("; ")),
            pipes_held_open,
        })
    }
}
