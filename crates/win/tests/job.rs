#![cfg(windows)]
use std::thread::sleep;
use std::time::{Duration, Instant};
use win::job::SessionJob;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

const MAX: usize = 1 << 20;

fn alive(pid: u32) -> bool {
    // SAFETY: plain open/query/close on a pid; handle closed before return.
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        let mut code = 0u32;
        let ok = GetExitCodeProcess(h, &mut code).is_ok();
        let _ = CloseHandle(h);
        ok && code == 259 // STILL_ACTIVE
    }
}

fn sh(s: &SessionJob, script: &str, secs: u64, max: usize) -> win::job::RunOutput {
    s.run("cmd".as_ref(), &["/c".as_ref(), script.as_ref()], None, Duration::from_secs(secs), max).unwrap()
}

#[test]
fn timeout_kills_command_tree_and_keeps_partial_output() {
    let s = SessionJob::new().unwrap();
    let out = sh(&s, "echo started & start /b ping -n 30 127.0.0.1 >nul & ping -n 30 127.0.0.1 >nul", 1, MAX);
    assert!(out.timed_out);
    assert_eq!(out.exit_code, None);
    assert!(String::from_utf8_lossy(&out.stdout).contains("started"), "partial output kept");
    assert!(out.read_error.is_none(), "{:?}", out.read_error);
    sleep(Duration::from_millis(500));
    assert!(s.process_ids().unwrap().is_empty());
}

#[test]
fn captures_exit_code_and_output() {
    let s = SessionJob::new().unwrap();
    let out = sh(&s, "echo oi & echo err 1>&2 & exit 3", 5, MAX);
    assert_eq!(out.exit_code, Some(3));
    assert!(!out.timed_out && !out.stdout_truncated && !out.stderr_truncated);
    assert!(String::from_utf8_lossy(&out.stdout).contains("oi"));
    assert!(String::from_utf8_lossy(&out.stderr).contains("err"));
}

#[test]
fn background_child_survives_command_but_dies_with_session() {
    let s = SessionJob::new().unwrap();
    let out = sh(&s, "start /b ping -n 30 127.0.0.1 >nul", 5, MAX);
    assert_eq!(out.exit_code, Some(0));
    assert!(out.pipes_held_open, "surviving child holds the pipe");
    assert!(out.read_error.is_none(), "{:?}", out.read_error);
    sleep(Duration::from_millis(300));
    let pids = s.process_ids().unwrap();
    assert!(!pids.is_empty() && pids.iter().all(|&p| alive(p)));
    drop(s);
    let t = Instant::now();
    while pids.iter().any(|&p| alive(p)) {
        assert!(t.elapsed() < Duration::from_secs(3), "survivors after session drop");
        sleep(Duration::from_millis(100));
    }
}

#[test]
fn timeout_spares_other_commands_in_session() {
    let s = SessionJob::new().unwrap();
    std::thread::scope(|sc| {
        let long = sc.spawn(|| sh(&s, "ping -n 30 127.0.0.1 >nul", 5, MAX));
        let t = Instant::now();
        let first = loop {
            let p = s.process_ids().unwrap();
            if !p.is_empty() {
                break p;
            }
            assert!(t.elapsed() < Duration::from_secs(3));
            sleep(Duration::from_millis(50));
        };
        let second = sh(&s, "ping -n 30 127.0.0.1 >nul", 1, MAX);
        assert!(second.timed_out);
        sleep(Duration::from_millis(300));
        assert!(first.iter().all(|&p| alive(p)), "first command was killed too");
        assert!(long.join().unwrap().timed_out);
    });
}

#[test]
fn truncates_at_max_bytes() {
    let s = SessionJob::new().unwrap();
    let out = sh(&s, "echo aaaaaaaaaaaaaaaaaaaa", 5, 4);
    assert_eq!(out.stdout, b"aaaa");
    assert!(out.stdout_truncated && !out.stderr_truncated);
}

#[test]
fn keep_awake_nested() {
    let a = win::power::KeepAwake::new().unwrap();
    let b = win::power::KeepAwake::new().unwrap();
    drop(a);
    drop(b);
    drop(win::power::KeepAwake::new().unwrap());
}
