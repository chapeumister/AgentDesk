use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use base64::{Engine, engine::general_purpose::STANDARD as B64};
use proto::{ErrorCode, ToolResult};
use serde_json::{Value, json};

use super::{fail, invalid, io_err, opt_bool, opt_u64, str_arg};

const READ_LIMIT: u64 = 4 << 20;

const RESERVED: [&str; 4] = ["CON", "PRN", "AUX", "NUL"];

fn is_reserved(component: &str) -> bool {
    let stem = component.split('.').next().unwrap_or("").trim_end_matches(' ').to_uppercase();
    if RESERVED.contains(&stem.as_str()) {
        return true;
    }
    let c: Vec<char> = stem.chars().collect();
    // COM1-9 / LPT1-9, including the superscript digits Windows also reserves.
    c.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && matches!(c[3], '1'..='9' | '\u{b9}' | '\u{b2}' | '\u{b3}')
}

/// Robustness policy (not a security barrier; the agent has a shell): refuse the `\\.\`
/// device namespace, `\\?\` paths that are not a drive or UNC, and DOS reserved names.
fn check_policy(key: &str, s: &str) -> Result<(), ToolResult> {
    if s.contains('\0') {
        return Err(invalid(format!("`{key}` contains a NUL character")));
    }
    let n = s.replace('/', "\\");
    let bad = |why: &str| Err(fail(ErrorCode::InvalidArgs, format!("`{key}`: {why}"), "use a normal file path (drive, UNC or profile-relative); device paths and reserved names are refused"));
    if n.starts_with("\\\\.\\") {
        return bad("device namespace paths are not allowed");
    }
    if let Some(rest) = n.strip_prefix("\\\\?\\") {
        let b = rest.as_bytes();
        let drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\';
        let unc = rest.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("UNC\\"));
        if !drive && !unc {
            return bad("only drive and UNC paths are allowed after \\\\?\\");
        }
    }
    if n.split('\\').any(is_reserved) {
        return bad("path contains a reserved device name (CON, NUL, COM1, ...)");
    }
    Ok(())
}

/// Absolute paths as given; relative ones against `%USERPROFILE%`.
fn resolve(args: &Value, key: &str) -> Result<PathBuf, ToolResult> {
    let s = str_arg(args, key)?;
    if s.is_empty() {
        return Err(invalid(format!("`{key}` is empty")));
    }
    check_policy(key, s)?;
    let p = Path::new(s);
    if p.is_absolute() {
        return Ok(p.to_path_buf());
    }
    if p.has_root() || p.components().next().is_some_and(|c| matches!(c, std::path::Component::Prefix(_))) {
        return Err(invalid(format!("`{key}` must be absolute or relative to the user profile")));
    }
    match std::env::var_os("USERPROFILE") {
        Some(h) => Ok(Path::new(&h).join(p)),
        None => Err(fail(ErrorCode::Internal, "USERPROFILE is not set", "use an absolute path")),
    }
}

const LIST_CAP: usize = 5000;
/// Maximum iterator calls per listing, so a huge or failing directory cannot stall the call.
const CALL_CAP: usize = 100_000;

pub fn list(args: &Value) -> ToolResult {
    list_capped(args, LIST_CAP)
}

fn list_capped(args: &Value, cap: usize) -> ToolResult {
    let path = match resolve(args, "path") {
        Ok(p) => p,
        Err(e) => return e,
    };
    let rd = match fs::read_dir(&path) {
        Ok(r) => r,
        Err(e) => return io_err("fs_list", e),
    };
    let entry = |e: &fs::DirEntry| {
        let md = e.path().symlink_metadata().ok()?;
        let ft = md.file_type();
        let kind = if ft.is_symlink() { "link" } else if ft.is_dir() { "dir" } else { "file" };
        let modified = md.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs());
        Some(json!({"name": e.file_name().to_string_lossy(), "kind": kind, "size": md.len(), "modified": modified}))
    };
    scan(rd, cap, CALL_CAP, entry)
}

/// Walk a directory iterator. `calls` counts `next()` calls and is independent of `total`
/// (enumerated entries) and `errors`, so a stream of errors cannot loop forever. `describe`
/// returns None for an entry whose metadata cannot be read.
fn scan<T>(
    mut rd: impl Iterator<Item = std::io::Result<T>>,
    cap: usize,
    call_cap: usize,
    describe: impl Fn(&T) -> Option<Value>,
) -> ToolResult {
    let mut items = Vec::new();
    let (mut calls, mut total, mut errors, mut capped) = (0usize, 0usize, 0usize, false);
    loop {
        // Never ask for call call_cap + 1.
        if calls >= call_cap {
            capped = true;
            break;
        }
        calls += 1;
        let Some(ent) = rd.next() else { break };
        let Ok(ent) = ent else {
            // An iterator error means some entries may be missing from the count.
            errors += 1;
            capped = true;
            continue;
        };
        total += 1;
        if items.len() >= cap {
            continue;
        }
        match describe(&ent) {
            Some(v) => items.push(v),
            None => errors += 1,
        }
    }
    items.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    // `total` counts enumerated entries; exact unless `total_is_lower_bound`. `errors` counts
    // entries that failed to enumerate or could not be read.
    ToolResult::ok(json!({"entries": items, "truncated": total > cap, "total": total, "total_is_lower_bound": capped, "errors": errors}))
}

pub fn read(args: &Value) -> ToolResult {
    let path = match resolve(args, "path") {
        Ok(p) => p,
        Err(e) => return e,
    };
    let (offset, length) = match (opt_u64(args, "offset"), opt_u64(args, "length")) {
        (Ok(o), Ok(l)) => (o.unwrap_or(0), l),
        (Err(e), _) | (_, Err(e)) => return e,
    };
    let mut f = match fs::File::open(&path) {
        Ok(f) => f,
        Err(e) => return io_err("fs_read", e),
    };
    let size = match f.metadata() {
        Ok(m) if m.is_dir() => return invalid("path is a directory; use fs_list"),
        Ok(m) => m.len(),
        Err(e) => return io_err("fs_read", e),
    };
    if offset >= size {
        return ToolResult::ok(json!({"encoding": "utf8", "data": "", "size": size, "offset": offset, "eof": true}));
    }
    let want = length.unwrap_or_else(|| size.saturating_sub(offset));
    if want > READ_LIMIT {
        return fail(ErrorCode::TooLarge, format!("requested {want} bytes; the limit is {READ_LIMIT} per call"), "read in chunks with offset and length (length <= 4194304)");
    }
    let mut buf = Vec::new();
    if let Err(e) = f.seek(SeekFrom::Start(offset)).and_then(|_| f.take(want).read_to_end(&mut buf)) {
        return io_err("fs_read", e);
    }
    let eof = offset + buf.len() as u64 >= size;
    // A chunk cut mid-character is not valid UTF-8 and comes back as base64.
    let (encoding, data) = match String::from_utf8(buf) {
        Ok(s) => ("utf8", s),
        Err(e) => ("base64", B64.encode(e.as_bytes())),
    };
    ToolResult::ok(json!({"encoding": encoding, "data": data, "size": size, "offset": offset, "eof": eof}))
}

pub fn write(args: &Value) -> ToolResult {
    let path = match resolve(args, "path") {
        Ok(p) => p,
        Err(e) => return e,
    };
    let content = match str_arg(args, "content") {
        Ok(c) => c,
        Err(e) => return e,
    };
    let bytes = match args.get("encoding") {
        None => content.as_bytes().to_vec(),
        Some(Value::String(e)) if e == "utf8" => content.as_bytes().to_vec(),
        Some(Value::String(e)) if e == "base64" => match B64.decode(content) {
            Ok(b) => b,
            Err(e) => return invalid(format!("content is not valid base64: {e}")),
        },
        Some(_) => return invalid("`encoding` must be \"utf8\" or \"base64\""),
    };
    let overwrite = match opt_bool(args, "overwrite") {
        Ok(b) => b,
        Err(e) => return e,
    };
    let mut o = OpenOptions::new();
    o.write(true);
    if overwrite { o.create(true).truncate(true) } else { o.create_new(true) };
    match o.open(&path).and_then(|mut f| f.write_all(&bytes)) {
        Ok(()) => ToolResult::ok(json!({"ok": true})),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            fail(ErrorCode::Denied, "file already exists", "pass overwrite: true to replace it")
        }
        Err(e) => io_err("fs_write", e),
    }
}

pub fn delete(args: &Value) -> ToolResult {
    let path = match resolve(args, "path") {
        Ok(p) => p,
        Err(e) => return e,
    };
    let recursive = match opt_bool(args, "recursive") {
        Ok(b) => b,
        Err(e) => return e,
    };
    let ft = match path.symlink_metadata() {
        Ok(m) => m.file_type(),
        Err(e) => return io_err("fs_delete", e),
    };
    let r = if ft.is_dir() {
        if !recursive {
            return invalid("path is a directory; pass recursive: true to delete it and its contents");
        }
        fs::remove_dir_all(&path)
    } else {
        // A directory symlink needs remove_dir on Windows.
        fs::remove_file(&path).or_else(|e| if ft.is_symlink() { fs::remove_dir(&path) } else { Err(e) })
    };
    match r {
        Ok(()) => ToolResult::ok(json!({"ok": true})),
        Err(e) => io_err("fs_delete", e),
    }
}

pub fn mv(args: &Value) -> ToolResult {
    let (from, to) = match (resolve(args, "from"), resolve(args, "to")) {
        (Ok(f), Ok(t)) => (f, t),
        (Err(e), _) | (_, Err(e)) => return e,
    };
    match win::fs::move_no_replace(&from, &to) {
        Ok(()) => ToolResult::ok(json!({"ok": true})),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            fail(ErrorCode::Denied, "destination already exists", "delete the destination first or choose another name")
        }
        Err(e) => move_err(e),
    }
}

/// ERROR_NOT_SAME_DEVICE (17): moves never copy across volumes.
fn move_err(e: std::io::Error) -> ToolResult {
    if e.raw_os_error() == Some(17) {
        return fail(ErrorCode::InvalidArgs, "source and destination are on different volumes", "different volume: copy with fs_read/fs_write or shell, then delete");
    }
    io_err("fs_move", e)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_counts_calls_independently_of_total_and_errors() {
        use std::io::{Error, ErrorKind};
        let d = |n: &String| (n != "bad").then(|| json!({"name": n}));
        let mixed = ["b", "a", "bad", "c"].map(|n| Ok(n.to_string())).into_iter().chain([Err(Error::from(ErrorKind::Other))]);
        let r = scan(mixed, 3, 100, d).content;
        assert_eq!(r["entries"].as_array().unwrap().len(), 3);
        assert_eq!((r["total"].clone(), r["errors"].clone(), r["truncated"].clone(), r["total_is_lower_bound"].clone()), (json!(4), json!(2), json!(true), json!(true)));
        // endless stream of errors stops at the call cap
        let calls = std::cell::Cell::new(0);
        let errs = std::iter::repeat_with(|| {
            calls.set(calls.get() + 1);
            Err::<String, _>(Error::from(ErrorKind::Other))
        });
        let r = scan(errs, 5, 7, d).content;
        assert_eq!(calls.get(), 7);
        assert_eq!((r["errors"].clone(), r["total"].clone(), r["total_is_lower_bound"].clone()), (json!(7), json!(0), json!(true)));
        // clean listing under the cap is exact
        let r = scan(["x", "y"].map(|n| Ok(n.to_string())).into_iter(), 5, 7, d).content;
        assert_eq!((r["total"].clone(), r["total_is_lower_bound"].clone(), r["truncated"].clone()), (json!(2), json!(false), json!(false)));
    }

    #[test]
    fn cross_volume_move_maps_to_invalid_args() {
        let r = move_err(std::io::Error::from_raw_os_error(17));
        assert_eq!(r.error.as_ref().unwrap().code, ErrorCode::InvalidArgs);
        assert!(r.error.unwrap().hint.unwrap().contains("different volume"));
    }

    #[test]
    fn reserved_names() {
        for n in ["CON", "con.txt", "Nul", "com1", "LPT9.x", "COM\u{b9}", "lpt\u{b3}.log", "aux "] {
            assert!(is_reserved(n), "{n}");
        }
        for n in ["COM0", "COM10", "console", "com", "x.con"] {
            assert!(!is_reserved(n), "{n}");
        }
    }

    #[test]
    fn list_cap_truncates_and_reports_total() {
        let d = std::env::temp_dir().join(format!("agentdesk-cap-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        for i in 0..5 {
            std::fs::write(d.join(format!("f{i}")), "").unwrap();
        }
        let r = list_capped(&json!({"path": d.to_string_lossy()}), 3);
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(r.content["truncated"], true);
        assert_eq!(r.content["total"], 5);
        assert_eq!(r.content["entries"].as_array().unwrap().len(), 3);
    }
}
