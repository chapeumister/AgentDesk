//! Local Windows event that only ends an attended AgentDesk session.

use std::io::{self, ErrorKind};

use windows::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, GetLastError, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::System::Threading::{
    CreateEventW, EVENT_MODIFY_STATE, OpenEventW, SetEvent, WaitForSingleObject,
};
use windows::core::{PCWSTR, w};

use crate::job::Owned;

const NAME: PCWSTR = w!(r"Local\AgentDesk.AttendedSessionStop");

pub struct StopEvent(Owned);

impl StopEvent {
    pub fn register() -> io::Result<Self> {
        Self::register_named(NAME)
    }

    fn register_named(name: PCWSTR) -> io::Result<Self> {
        // SAFETY: the wide string is live for this call. The event uses the
        // current user's default object ACL and the current session namespace.
        let handle = unsafe { CreateEventW(None, true, false, name) }.map_err(io::Error::other)?;
        // SAFETY: GetLastError immediately follows the successful event creation.
        let existing = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        let handle = Owned(handle);
        if existing {
            return Err(io::Error::new(
                ErrorKind::AlreadyExists,
                "another AgentDesk host is registered in this desktop session",
            ));
        }
        Ok(Self(handle))
    }

    pub fn wait(&self) -> io::Result<()> {
        self.wait_for(u32::MAX).map(|_| ())
    }

    fn wait_for(&self, milliseconds: u32) -> io::Result<bool> {
        // SAFETY: the event handle is kept alive for the wait.
        match unsafe { WaitForSingleObject(self.0.0, milliseconds) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(io::Error::last_os_error()),
        }
    }

    pub fn signal(&self) -> io::Result<()> {
        // SAFETY: this handle has the event modification right.
        unsafe { SetEvent(self.0.0) }.map_err(io::Error::other)
    }
}

pub fn request_stop() -> io::Result<bool> {
    request_stop_named(NAME)
}

fn request_stop_named(name: PCWSTR) -> io::Result<bool> {
    // SAFETY: the wide string is live for the call, and only the signal right is requested.
    let handle = match unsafe { OpenEventW(EVENT_MODIFY_STATE, false, name) } {
        Ok(handle) => Owned(handle),
        Err(error) if error.code() == ERROR_FILE_NOT_FOUND.to_hresult() => return Ok(false),
        Err(error) => return Err(io::Error::other(error)),
    };
    // SAFETY: this owned handle was opened with EVENT_MODIFY_STATE.
    unsafe { SetEvent(handle.0) }.map_err(io::Error::other)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::HSTRING;

    #[test]
    fn local_signal_is_limited_to_one_registered_session() {
        let fixture = HSTRING::from(format!(
            "Local\\AgentDesk.SignalTest.{}",
            std::process::id()
        ));
        let name = PCWSTR(fixture.as_ptr());
        assert!(!request_stop_named(name).unwrap());
        let stop = StopEvent::register_named(name).unwrap();
        assert_eq!(
            StopEvent::register_named(name).err().unwrap().kind(),
            ErrorKind::AlreadyExists
        );
        assert!(!stop.wait_for(0).unwrap());
        assert!(request_stop_named(name).unwrap());
        assert!(stop.wait_for(0).unwrap());
        drop(stop);
        assert!(!request_stop_named(name).unwrap());
    }
}
