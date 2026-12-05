#![cfg(windows)]
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use host::tools::dispatch as d;
use proto::{ErrorCode, ToolResult};
use serde_json::{Value, json};
use win::job::SessionJob;

fn job() -> Arc<SessionJob> {
    Arc::new(SessionJob::new().unwrap())
}

/// PowerShell startup is slow under load; one shell at a time keeps timeouts honest.
static SHELL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn run(tool: &str, args: Value) -> ToolResult {
    let _g = if tool == "shell" { Some(SHELL.lock().await) } else { None };
    d(job(), tool, args).await
}

/// Unique temp dir, removed on drop.
struct Tmp(PathBuf);
impl Tmp {
    fn new() -> Tmp {
        static N: AtomicU32 = AtomicU32::new(0);
        let p = std::env::temp_dir().join(format!("agentdesk-t4-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&p).unwrap();
        Tmp(p)
    }
    fn file(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().into_owned()
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn code(r: &ToolResult) -> ErrorCode {
    r.error.as_ref().expect("expected error").code
}

#[tokio::test]
async fn shell_timeout_returns_partial_output() {
    let r = run("shell", json!({"cmd":"echo antes; Start-Sleep 30","timeout_ms":10000})).await;
    assert_eq!(code(&r), ErrorCode::Timeout);
    assert!(r.content["stdout"].as_str().unwrap().contains("antes"), "{r:?}");
    assert_eq!(r.content["timed_out"], true);
}

#[tokio::test]
async fn shell_output_is_utf8() {
    let r = run("shell", json!({"cmd":"Write-Output 'ação ç'"})).await;
    assert!(r.ok, "{r:?}");
    assert!(r.content["stdout"].as_str().unwrap().contains("ação ç"));
    assert_eq!(r.content["exit_code"], 0);
    assert!(r.content.get("truncated").is_none());
}

#[tokio::test]
async fn shell_clamps_huge_timeout() {
    let r = run("shell", json!({"cmd":"echo hi","timeout_ms":99999999})).await;
    assert!(r.ok);
    assert_eq!(r.content["timeout_clamped"], true);
}

#[tokio::test]
async fn shell_reports_detached_background_output() {
    let r = run("shell", json!({"cmd":"Start-Process ping -ArgumentList '-n','30','127.0.0.1' -NoNewWindow"})).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.content["background_output_detached"], true);
}

#[tokio::test]
async fn shell_truncates_at_1mib() {
    let r = run("shell", json!({"cmd":"[Console]::Out.Write('a' * 1200000)"})).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.content["stdout"].as_str().unwrap().len(), 1 << 20);
    assert_eq!(r.content["truncated"], true);
}

#[tokio::test]
async fn fs_read_too_large() {
    let t = Tmp::new();
    let p = t.file("big.bin");
    std::fs::write(&p, vec![b'a'; 5 * 1024 * 1024]).unwrap();
    let r = run("fs_read", json!({"path": p})).await;
    assert_eq!(code(&r), ErrorCode::TooLarge);
    assert!(r.error.unwrap().hint.unwrap().contains("offset"));
    let r = run("fs_read", json!({"path": p, "offset": 1024 * 1024})).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.content["eof"], true);
    assert_eq!(r.content["size"], 5 * 1024 * 1024);
}

#[tokio::test]
async fn fs_read_range_and_binary() {
    let t = Tmp::new();
    let p = t.file("b.bin");
    std::fs::write(&p, [0xff, 0x00, 0xfe]).unwrap();
    let r = run("fs_read", json!({"path": p})).await;
    assert_eq!(r.content["encoding"], "base64");
    assert_eq!(r.content["data"], "/wD+");
    let q = t.file("t.txt");
    std::fs::write(&q, "abcdef").unwrap();
    let r = run("fs_read", json!({"path": q, "offset": 1, "length": 2})).await;
    assert_eq!((r.content["data"].as_str().unwrap(), r.content["eof"].clone()), ("bc", json!(false)));
}

#[tokio::test]
async fn fs_write_refuses_overwrite_by_default() {
    let t = Tmp::new();
    let p = t.file("w.txt");
    assert!(run("fs_write", json!({"path": p, "content": "um"})).await.ok);
    let r = run("fs_write", json!({"path": p, "content": "dois"})).await;
    assert_eq!(code(&r), ErrorCode::Denied);
    assert!(r.error.unwrap().hint.unwrap().contains("overwrite"));
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "um");
    assert!(run("fs_write", json!({"path": p, "content": "ZG9pcw==", "encoding": "base64", "overwrite": true})).await.ok);
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "dois");
}

#[tokio::test]
async fn fs_list_move_delete() {
    let t = Tmp::new();
    std::fs::create_dir(t.0.join("sub")).unwrap();
    std::fs::write(t.0.join("a.txt"), "x").unwrap();
    let r = run("fs_list", json!({"path": t.0.to_string_lossy()})).await;
    assert_eq!(r.content["entries"][0]["name"], "a.txt");
    assert_eq!(r.content["entries"][0]["kind"], "file");
    assert_eq!(r.content["entries"][1]["kind"], "dir");
    assert_eq!((r.content["truncated"].clone(), r.content["total"].clone(), r.content["errors"].clone()), (json!(false), json!(2), json!(0)));
    let (a, b) = (t.file("a.txt"), t.file("b.txt"));
    assert!(run("fs_move", json!({"from": a, "to": b})).await.ok);
    assert_eq!(code(&run("fs_move", json!({"from": b, "to": t.file("sub")})).await), ErrorCode::Denied);
    assert_eq!(code(&run("fs_delete", json!({"path": t.file("sub")})).await), ErrorCode::InvalidArgs);
    assert!(run("fs_delete", json!({"path": t.file("sub"), "recursive": true})).await.ok);
    assert!(run("fs_delete", json!({"path": b})).await.ok);
    assert_eq!(code(&run("fs_delete", json!({"path": b})).await), ErrorCode::NotFound);
}

#[tokio::test]
async fn relative_paths_are_under_user_profile() {
    let r = run("fs_list", json!({"path": "."})).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(code(&run("fs_list", json!({"path": "\\windows"})).await), ErrorCode::InvalidArgs);
}

#[tokio::test]
async fn unknown_tool_is_invalid_args() {
    assert_eq!(code(&run("nope", json!({})).await), ErrorCode::InvalidArgs);
}

#[tokio::test]
async fn missing_or_wrong_arg_is_invalid_args() {
    assert_eq!(code(&run("shell", json!({})).await), ErrorCode::InvalidArgs);
    assert_eq!(code(&run("shell", json!({"cmd": 5})).await), ErrorCode::InvalidArgs);
    assert_eq!(code(&run("process_kill", json!({"pid": -1})).await), ErrorCode::InvalidArgs);
    assert_eq!(code(&run("fs_read", json!({"path": "x", "offset": "a"})).await), ErrorCode::InvalidArgs);
}

#[tokio::test]
async fn process_list_has_no_command_lines_and_kill_works() {
    let r = run("process_list", json!({})).await;
    let me = std::process::id() as u64;
    let mine = r.content.as_array().unwrap().iter().find(|p| p["pid"] == me).expect("own pid listed");
    let mut keys: Vec<_> = mine.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, ["exe", "memory_kb", "pid"]);

    let mut child = std::process::Command::new("ping").args(["-n", "30", "127.0.0.1"]).stdout(std::process::Stdio::null()).spawn().unwrap();
    let r = run("process_kill", json!({"pid": child.id()})).await;
    let waited = child.wait();
    assert!(r.ok, "{r:?}");
    assert!(!waited.unwrap().success());
    assert_eq!(code(&run("process_kill", json!({"pid": me})).await), ErrorCode::Denied);
}

#[tokio::test]
async fn app_launch_runs_target() {
    let r = run("app_launch", json!({"target": "cmd.exe", "args": ["/c", "exit"]})).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(code(&run("app_launch", json!({"target": "C:\\no\\such\\thing.exe"})).await), ErrorCode::Io);
}

#[tokio::test]
#[ignore = "touches the real clipboard"]
async fn clipboard_roundtrip() {
    // Race: another app could change the clipboard between this check and the writes below.
    match win::clipboard::has_non_text_formats() {
        Ok(false) => {}
        Ok(true) => return eprintln!("skipped: clipboard holds non-text formats that would be lost"),
        Err(e) => return eprintln!("skipped: cannot inspect clipboard formats: {e}"),
    }
    let prev = run("clipboard_get", json!({})).await;
    assert!(prev.ok, "{prev:?}");
    assert!(run("clipboard_set", json!({"text": "agentdesk-teste ação"})).await.ok);
    let got = run("clipboard_get", json!({})).await;
    // Restore (or clear, if it started empty) before asserting, then assert the restore.
    let restored = match prev.content["text"].as_str() {
        Some(t) => run("clipboard_set", json!({"text": t})).await.ok,
        None => win::clipboard::clear().is_ok(),
    };
    let after = run("clipboard_get", json!({})).await;
    assert!(after.ok, "re-read after restore failed: {after:?}");
    assert_eq!(got.content["text"], "agentdesk-teste ação");
    assert!(restored, "failed to restore the clipboard");
    assert_eq!(after.content["text"], prev.content["text"]);
}

#[tokio::test]
async fn path_policy_rejects_devices_and_reserved_names() {
    for p in [
        r"\\.\PhysicalDrive0",
        "//./C:/x",
        r"\\?\GLOBALROOT\Device\x",
        r"\\?\Volume{1}\x",
        r"C:\temp\CON",
        r"C:\temp\nul.txt",
        "com1",
        r"sub\LPT9.log",
        r"C:\temp\Aux .txt",
        "COM\u{b9}",
        "x\\lpt\u{b3}.txt",
        "COM\u{b2}.log",
    ] {
        let r = run("fs_list", json!({"path": p})).await;
        assert_eq!(code(&r), ErrorCode::InvalidArgs, "{p}");
        assert!(r.error.unwrap().hint.is_some());
    }
    // allowed classes reach the OS (ok or NotFound, never InvalidArgs)
    let t = Tmp::new();
    let up = format!("{}{}", r"\\?\", t.0.to_string_lossy());
    let r = run("fs_list", json!({"path": up})).await;
    assert!(r.ok, "{up}: {r:?}");
    let dd = format!(r"{}\sub\..", t.0.to_string_lossy());
    assert_ne!(run("fs_list", json!({"path": dd})).await.error.map(|e| e.code), Some(ErrorCode::InvalidArgs));
    let unc = run("fs_list", json!({"path": r"\\no-such-host\share"})).await;
    assert_ne!(code(&unc), ErrorCode::InvalidArgs);
    assert_ne!(code(&run("fs_list", json!({"path": "COM10x"})).await), ErrorCode::InvalidArgs);
}

#[tokio::test]
async fn fs_read_edges() {
    let t = Tmp::new();
    let p = t.file("e.txt");
    std::fs::write(&p, "abc").unwrap();
    for off in [3u64, 100, u64::MAX] {
        let r = run("fs_read", json!({"path": p, "offset": off})).await;
        assert!(r.ok, "{off}: {r:?}");
        assert_eq!((r.content["data"].as_str().unwrap(), r.content["eof"].clone()), ("", json!(true)));
    }
    // chunk splitting a multibyte char falls back to base64
    let q = t.file("u.txt");
    std::fs::write(&q, "aç").unwrap();
    let r = run("fs_read", json!({"path": q, "length": 2})).await;
    assert_eq!(r.content["encoding"], "base64");
    assert_eq!(r.content["eof"], false);
}

#[tokio::test]
async fn fs_write_bad_encoding_type_does_not_create_file() {
    let t = Tmp::new();
    let p = t.file("n.txt");
    for enc in [json!(5), json!(true), json!({"a": 1}), json!("latin1"), json!(null)] {
        let r = run("fs_write", json!({"path": p, "content": "x", "encoding": enc})).await;
        assert_eq!(code(&r), ErrorCode::InvalidArgs);
    }
    assert!(!std::path::Path::new(&p).exists());
}

#[tokio::test]
async fn fs_move_never_replaces() {
    let t = Tmp::new();
    std::fs::write(t.0.join("a"), "1").unwrap();
    std::fs::write(t.0.join("b"), "2").unwrap();
    let r = run("fs_move", json!({"from": t.file("a"), "to": t.file("b")})).await;
    assert_eq!(code(&r), ErrorCode::Denied);
    assert_eq!(std::fs::read_to_string(t.0.join("b")).unwrap(), "2");
}

#[tokio::test]
async fn nul_in_path_is_invalid_args_for_every_fs_tool() {
    let bad = "a\u{0}b";
    assert_eq!(code(&run("fs_move", json!({"from": bad, "to": "x"})).await), ErrorCode::InvalidArgs);
    assert_eq!(code(&run("fs_move", json!({"from": "x", "to": bad})).await), ErrorCode::InvalidArgs);
    for t in ["fs_list", "fs_read", "fs_delete"] {
        assert_eq!(code(&run(t, json!({"path": bad})).await), ErrorCode::InvalidArgs, "{t}");
    }
    assert_eq!(code(&run("fs_write", json!({"path": bad, "content": ""})).await), ErrorCode::InvalidArgs);
}

#[tokio::test]
async fn fs_move_handles_long_paths() {
    let t = Tmp::new();
    let mut d = t.0.clone();
    for i in 0..6 {
        d.push(format!("{i}{}", "x".repeat(50)));
    }
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("a.txt"), "hi").unwrap();
    let (a, b) = (d.join("a.txt"), d.join("b.txt"));
    assert!(a.to_string_lossy().len() > 260);
    let r = run("fs_move", json!({"from": a.to_string_lossy(), "to": b.to_string_lossy()})).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(std::fs::read_to_string(&b).unwrap(), "hi");
}
