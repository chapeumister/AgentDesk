#![forbid(unsafe_code)]

//! Durable JSON Lines audit records. Keep a checkpoint head independently to
//! detect removal of complete records from the end of the file.

use std::collections::BTreeSet;
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub type Seq = u64;
pub type Head = [u8; 32];

pub fn digest(bytes: &[u8]) -> Head {
    Sha256::digest(bytes).into()
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub entries: u64,
    pub head: Head,
    pub unknown_outcome: Vec<Seq>,
}

#[derive(Debug)]
pub enum ChainError {
    Io(io::Error),
    Mismatch { seq: Seq },
    HeadMismatch,
}

impl fmt::Display for ChainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "opening or reading action log: {error}"),
            Self::Mismatch { seq } => write!(f, "invalid action log record at sequence {seq}"),
            Self::HeadMismatch => f.write_str("action log head differs from the saved head"),
        }
    }
}

impl std::error::Error for ChainError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for ChainError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

#[derive(Deserialize, Serialize)]
struct Entry {
    seq: Seq,
    prev: String,
    ts: u64,
    #[serde(flatten)]
    payload: Payload,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Payload {
    Intent {
        req_id: u64,
        tool: String,
        args: Value,
    },
    Result {
        intent_seq: Seq,
        result_hash: String,
    },
}

#[derive(Default)]
struct State {
    entries: u64,
    head: Head,
    pending: BTreeSet<Seq>,
}

impl State {
    fn record(&mut self, entry: &Entry, head: Head) -> Result<(), ChainError> {
        match &entry.payload {
            Payload::Intent { .. } => {
                self.pending.insert(entry.seq);
            }
            Payload::Result {
                intent_seq,
                result_hash,
            } => {
                let valid_hash = result_hash.len() == 64
                    && result_hash
                        .bytes()
                        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
                if !valid_hash || !self.pending.remove(intent_seq) {
                    return Err(ChainError::Mismatch { seq: entry.seq });
                }
            }
        }
        self.entries = entry.seq;
        self.head = head;
        Ok(())
    }
}

pub struct ActionLog {
    file: File,
    state: State,
    write_failed: bool,
}

impl ActionLog {
    /// Open and verify a log before resuming it. On Windows, allow concurrent
    /// readers and reserve write access to this handle.
    pub fn open(path: &Path) -> io::Result<Self> {
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_SHARE_READ: u32 = 1;
            options.share_mode(FILE_SHARE_READ);
        }
        let mut file = options.open(path)?;
        let state = read_chain(BufReader::new(&mut file)).map_err(|error| match error {
            ChainError::Io(error) => error,
            other => io::Error::new(io::ErrorKind::InvalidData, other),
        })?;
        Ok(Self {
            file,
            state,
            write_failed: false,
        })
    }

    /// Persist the intent and return its sequence number before the caller acts.
    pub fn intent(&mut self, req_id: u64, tool: &str, args: &Value) -> io::Result<Seq> {
        let mut args = args.clone();
        let secret = match tool {
            "clipboard_set" => args.get_mut("text"),
            "fs_write" => args.get_mut("content"),
            _ => None,
        };
        if let Some(secret) = secret {
            let bytes = canonical_json(secret)?;
            *secret = json!({ "sha256": hex(&digest(&bytes)) });
        }
        self.append(Payload::Intent {
            req_id,
            tool: tool.to_owned(),
            args,
        })
    }

    /// Persist the caller-supplied hash of the outcome.
    pub fn result(&mut self, seq: Seq, result_hash: Head) -> io::Result<Head> {
        if !self.state.pending.contains(&seq) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unknown or completed intent",
            ));
        }
        self.append(Payload::Result {
            intent_seq: seq,
            result_hash: hex(&result_hash),
        })?;
        Ok(self.state.head)
    }

    fn append(&mut self, payload: Payload) -> io::Result<Seq> {
        if self.write_failed {
            return Err(io::Error::other(
                "action log needs verification after a write failure",
            ));
        }
        let seq = self
            .state
            .entries
            .checked_add(1)
            .ok_or_else(|| io::Error::other("action log sequence exhausted"))?;
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?;
        let entry = Entry {
            seq,
            prev: hex(&self.state.head),
            ts: u64::try_from(ts.as_millis()).map_err(io::Error::other)?,
            payload,
        };
        let (mut line, head) = encode(&entry, self.state.head)?;
        line.push(b'\n');
        if let Err(error) = self
            .file
            .write_all(&line)
            .and_then(|()| self.file.sync_data())
        {
            self.write_failed = true;
            return Err(error);
        }
        self.state.record(&entry, head).map_err(io::Error::other)?;
        Ok(seq)
    }
}

pub fn verify(path: &Path) -> Result<Report, ChainError> {
    let state = read_chain(BufReader::new(File::open(path)?))?;
    Ok(Report {
        entries: state.entries,
        head: state.head,
        unknown_outcome: state.pending.into_iter().collect(),
    })
}

/// Verify that the entire log ends at the independently saved head.
pub fn verify_with_head(path: &Path, expected: Head) -> Result<Report, ChainError> {
    let report = verify(path)?;
    if report.head != expected {
        return Err(ChainError::HeadMismatch);
    }
    Ok(report)
}

fn read_chain(mut reader: impl BufRead) -> Result<State, ChainError> {
    let mut state = State::default();
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line)? != 0 {
        let seq = state.entries.saturating_add(1);
        let mismatch = || ChainError::Mismatch { seq };
        let bytes = line.strip_suffix(b"\n").ok_or_else(mismatch)?;
        let mut value: Value = serde_json::from_slice(bytes).map_err(|_| mismatch())?;
        value.as_object_mut().ok_or_else(mismatch)?.remove("hash");
        let entry: Entry = serde_json::from_value(value).map_err(|_| mismatch())?;
        if entry.seq != seq || entry.prev != hex(&state.head) {
            return Err(mismatch());
        }
        let (encoded, head) = encode(&entry, state.head).map_err(|_| mismatch())?;
        if encoded != bytes {
            return Err(mismatch());
        }
        state.record(&entry, head)?;
        line.clear();
    }
    Ok(state)
}

fn encode(entry: &Entry, prev: Head) -> Result<(Vec<u8>, Head), serde_json::Error> {
    let mut value = serde_json::to_value(entry)?;
    value.sort_all_objects();
    let bytes = serde_json::to_vec(&value)?;
    let head: Head = Sha256::new()
        .chain_update(prev)
        .chain_update(bytes)
        .finalize()
        .into();
    value["hash"] = Value::String(hex(&head));
    Ok((canonical_json(&mut value)?, head))
}

fn canonical_json(value: &mut Value) -> Result<Vec<u8>, serde_json::Error> {
    value.sort_all_objects();
    serde_json::to_vec(value)
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        output.push(char::from(DIGITS[usize::from(byte >> 4)]));
        output.push(char::from(DIGITS[usize::from(byte & 0xf)]));
    }
    output
}

#[cfg(test)]
mod tests;
