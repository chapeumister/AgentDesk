#![cfg(windows)]

use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use host::probe;

#[test]
fn fast_probe_reports_the_local_windows_build() {
    let start = Instant::now();
    let facts = probe::fast();
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_millis(300),
        "fast probe took {elapsed:?}"
    );
    assert!(facts.windows.is_some());
    // An unattended CI runner can have no interactive display.
    assert_eq!(facts.monitors.is_some(), facts.virtual_screen.is_some());
}

#[test]
fn live_checks_respect_a_short_budget() {
    let mut facts = probe::Facts::default();
    let start = Instant::now();
    probe::live(&mut facts, Duration::from_millis(20));
    assert!(start.elapsed() < Duration::from_millis(500));

    probe::live(&mut facts, Duration::ZERO);
    assert!(facts.cmd_ok.is_none());
    assert!(facts.powershell_mode.is_none());
}

#[test]
fn cli_renders_the_local_card_and_rejects_other_arguments() {
    let host = env!("CARGO_BIN_EXE_agentdesk-host");
    let output = Command::new(host).arg("--probe").output().unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let card = String::from_utf8(output.stdout).unwrap();
    assert!(card.starts_with("shell:"));
    assert!(card.contains("Windows"));
    assert!(card.contains("portable"));
    let invalid = Command::new(host).arg("--invalid").output().unwrap();
    assert_eq!(invalid.status.code(), Some(2));
}

#[test]
fn cli_persists_the_intent_and_hashes_the_output() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "agentdesk-probe-{}-{stamp}.jsonl",
        std::process::id()
    ));
    let host = env!("CARGO_BIN_EXE_agentdesk-host");
    let probe = Command::new(host)
        .args(["--probe", "--audit-log"])
        .arg(&path)
        .output()
        .unwrap();
    let report = Command::new(host)
        .arg("--verify-log")
        .arg(&path)
        .output()
        .unwrap();
    let audit = std::fs::read_to_string(&path);
    let _ = std::fs::remove_file(&path);
    assert!(
        probe.status.success(),
        "{}",
        String::from_utf8_lossy(&probe.stderr)
    );
    assert!(
        report.status.success(),
        "{}",
        String::from_utf8_lossy(&report.stderr)
    );

    let report: serde_json::Value = serde_json::from_slice(&report.stdout).unwrap();
    assert_eq!(report["entries"], 2);
    assert_eq!(report["unknown_outcome"], serde_json::json!([]));
    let audit = audit.unwrap();
    let mut entries = audit
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap());
    let intent = entries.next().unwrap();
    let result = entries.next().unwrap();
    assert_eq!(intent["kind"], "intent");
    assert_eq!(intent["tool"], "probe");
    assert_eq!(result["intent_seq"], intent["seq"]);
    assert_eq!(result["hash"], report["head"]);
    let expected: String = chainlog::digest(&probe.stdout)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(result["result_hash"], expected);
}

#[test]
fn unattended_invocation_and_nonlocal_relay_fail_before_opening_the_audit_log() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "agentdesk-consent-{}-{stamp}.jsonl",
        std::process::id()
    ));
    let host = env!("CARGO_BIN_EXE_agentdesk-host");
    for (relay, code, message) in [
        ("ws://127.0.0.1:8787", 1, "terminal interativo"),
        ("wss://example.invalid", 2, "relay_not_local"),
    ] {
        let result = Command::new(host)
            .args(["--serve-local", relay, "--audit-log"])
            .arg(&path)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(code));
        assert!(String::from_utf8_lossy(&result.stderr).contains(message));
        assert!(!path.exists());
    }
}
