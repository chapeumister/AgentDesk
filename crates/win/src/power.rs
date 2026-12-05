use std::io;
use std::sync::mpsc::{self, Sender};
use std::sync::{Mutex, MutexGuard};
use std::thread::{self, JoinHandle};

use windows::Win32::System::Power::{ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState};

struct State {
    count: usize,
    worker: Option<(Sender<()>, JoinHandle<()>)>,
}
static STATE: Mutex<State> = Mutex::new(State { count: 0, worker: None });

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|p| p.into_inner())
}

/// Keeps the system awake while at least one instance is alive. The execution state is
/// per-thread, so one dedicated worker thread holds it; instances are refcounted and
/// may be created, sent and dropped on any thread without cancelling each other.
pub struct KeepAwake(());

impl KeepAwake {
    pub fn new() -> io::Result<KeepAwake> {
        let mut s = state();
        if s.count == 0 {
            let (stop_tx, stop_rx) = mpsc::channel::<()>();
            let (ready_tx, ready_rx) = mpsc::channel::<io::Result<()>>();
            let h = thread::spawn(move || {
                // SAFETY: plain Win32 call, no pointers. Returns 0 on failure.
                let ok = unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) }.0 != 0;
                let _ = ready_tx.send(if ok { Ok(()) } else { Err(io::Error::last_os_error()) });
                if ok {
                    let _ = stop_rx.recv(); // returns on stop signal or when the sender is dropped
                    // SAFETY: plain Win32 call, no pointers.
                    unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
                }
            });
            match ready_rx.recv() {
                Ok(Ok(())) => s.worker = Some((stop_tx, h)),
                Ok(Err(e)) => {
                    let _ = h.join();
                    return Err(e);
                }
                Err(_) => return Err(io::Error::other("keep-awake thread died")),
            }
        }
        s.count += 1;
        Ok(KeepAwake(()))
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        let mut s = state();
        s.count -= 1;
        if s.count == 0 {
            if let Some((tx, h)) = s.worker.take() {
                let _ = tx.send(()); // worker also exits if the receiver sees a disconnect
                let _ = h.join();
            }
        }
    }
}
