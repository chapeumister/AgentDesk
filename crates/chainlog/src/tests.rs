use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("agentdesk-chainlog-{}-{id}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("creating test directory: {error}"),
            }
        }
    }

    fn log(&self) -> PathBuf {
        self.0.join("actions.jsonl")
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.log());
        let _ = fs::remove_dir(&self.0);
    }
}

#[test]
fn unfinished_intents_are_reported_and_results_may_arrive_out_of_order() {
    let tmp = TestDir::new();
    let path = tmp.log();
    let mut log = ActionLog::open(&path).unwrap();
    let first = log.intent(1, "probe", &json!({})).unwrap();
    let pending = log.intent(2, "probe", &json!({})).unwrap();
    let third = log.intent(3, "probe", &json!({})).unwrap();
    let report = verify(&path).unwrap();
    assert_eq!(report.entries, 3);
    assert_eq!(report.unknown_outcome, vec![first, pending, third]);

    log.result(third, [3; 32]).unwrap();
    let head = log.result(first, [1; 32]).unwrap();
    assert_eq!(
        verify_with_head(&path, head).unwrap(),
        Report {
            entries: 5,
            head,
            unknown_outcome: vec![pending],
        }
    );
    for invalid in [first, 4, 999] {
        assert_eq!(
            log.result(invalid, [0; 32]).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
    assert_eq!(verify(&path).unwrap().entries, 5);
}

#[test]
fn reopening_keeps_the_head_and_unfinished_intents() {
    let tmp = TestDir::new();
    let path = tmp.log();
    let mut log = ActionLog::open(&path).unwrap();
    let first = log
        .intent(14, "probe", &json!({"samples": [1.2345678901234567]}))
        .unwrap();
    let before = verify(&path).unwrap();
    drop(log);

    let mut log = ActionLog::open(&path).unwrap();
    assert_eq!(verify(&path).unwrap(), before);
    assert_eq!(log.intent(14, "probe", &json!({})).unwrap(), 2);
    let head = log.result(first, [14; 32]).unwrap();
    let after = verify_with_head(&path, head).unwrap();
    assert_eq!(after.entries, 3);
    assert_eq!(after.unknown_outcome, vec![2]);
}

#[test]
fn editing_a_record_breaks_the_chain_and_prevents_reopening() {
    let tmp = TestDir::new();
    let path = tmp.log();
    let mut log = ActionLog::open(&path).unwrap();
    let seq = log.intent(1, "probe", &json!({})).unwrap();
    log.result(seq, [1; 32]).unwrap();
    drop(log);
    let edited = fs::read_to_string(&path)
        .unwrap()
        .replacen("probe", "Probe", 1);
    fs::write(&path, edited).unwrap();

    assert!(matches!(
        verify(&path),
        Err(ChainError::Mismatch { seq: 1 })
    ));
    assert!(
        matches!(ActionLog::open(&path), Err(error) if error.kind() == io::ErrorKind::InvalidData)
    );
}

#[test]
fn saved_head_detects_whole_record_truncation_and_partial_records_always_fail() {
    let tmp = TestDir::new();
    let path = tmp.log();
    let mut log = ActionLog::open(&path).unwrap();
    let seq = log.intent(1, "probe", &json!({})).unwrap();
    let first = fs::read(&path).unwrap();
    let head = log.result(seq, [1; 32]).unwrap();
    let mut partial = fs::read(&path).unwrap();
    drop(log);
    partial.pop();
    fs::write(&path, partial).unwrap();
    assert!(matches!(
        verify(&path),
        Err(ChainError::Mismatch { seq: 2 })
    ));
    fs::write(&path, first).unwrap();
    assert_eq!(verify(&path).unwrap().unknown_outcome, vec![seq]);
    assert!(matches!(
        verify_with_head(&path, head),
        Err(ChainError::HeadMismatch)
    ));
}

#[test]
fn clipboard_text_and_file_content_are_only_recorded_as_hashes() {
    let tmp = TestDir::new();
    let path = tmp.log();
    let mut log = ActionLog::open(&path).unwrap();
    let clipboard = json!({ "text": "clipboard-secret" });
    let file = json!({ "path": "fixture.txt", "encoding": "utf8", "content": "fixture-secret" });
    log.intent(1, "clipboard_set", &clipboard).unwrap();
    log.intent(2, "fs_write", &file).unwrap();
    let raw = fs::read_to_string(&path).unwrap();
    assert!(!raw.contains("clipboard-secret"));
    assert!(!raw.contains("fixture-secret"));
    let lines: Vec<Value> = raw
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let clipboard_hash = hex(&Sha256::digest(br#""clipboard-secret""#));
    let file_hash = hex(&Sha256::digest(br#""fixture-secret""#));
    assert_eq!(lines[0]["args"]["text"]["sha256"], clipboard_hash);
    assert_eq!(lines[1]["args"]["content"]["sha256"], file_hash);
    assert_eq!(lines[1]["args"]["path"], file["path"]);
    assert_eq!(lines[1]["args"]["encoding"], file["encoding"]);
    assert_eq!(verify(&path).unwrap().entries, 2);
}

#[cfg(windows)]
#[test]
fn windows_allows_readers_and_one_writer() {
    let tmp = TestDir::new();
    let path = tmp.log();
    let log = ActionLog::open(&path).unwrap();
    assert!(ActionLog::open(&path).is_err());
    assert_eq!(verify(&path).unwrap(), Report::default());
    drop(log);
    assert!(ActionLog::open(&path).is_ok());
}
