use std::ffi::OsStr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use proto::{ErrorCode, ToolResult};
use serde_json::{Value, json};
use win::job::SessionJob;

use super::{fail, invalid, io_err, opt_u64, str_arg};

const DEFAULT_MS: u64 = 60_000;
const MAX_MS: u64 = 600_000;
const MAX_BYTES: usize = 1 << 20;

/// UTF-8 when valid; otherwise the console OEM code page (PowerShell could not switch to
/// UTF-8, e.g. ConstrainedLanguage). A cut-off final character from truncation is ignored.
/// Returns (text, used_oem).
fn decode(b: &[u8], truncated: bool) -> (String, bool) {
    let mut b = b;
    if truncated {
        // The cap may have split a UTF-8 sequence: drop an incomplete tail (at most 3 bytes).
        if let Err(e) = std::str::from_utf8(b)
            && e.error_len().is_none()
        {
            b = &b[..e.valid_up_to()];
        }
    }
    match std::str::from_utf8(b) {
        Ok(s) => (s.to_string(), false),
        Err(_) => (win::text::decode_oem(b), true),
    }
}

pub async fn run(job: Arc<SessionJob>, args: Value) -> ToolResult {
    let cmd = match str_arg(&args, "cmd") {
        Ok(c) => c.to_string(),
        Err(e) => return e,
    };
    let cwd = match args.get("cwd") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(PathBuf::from(s)),
        Some(_) => return invalid("`cwd` must be a string"),
    };
    let requested = match opt_u64(&args, "timeout_ms") {
        Ok(v) => v.unwrap_or(DEFAULT_MS),
        Err(e) => return e,
    };
    if requested == 0 {
        return invalid("`timeout_ms` must be greater than 0");
    }
    let clamped = requested > MAX_MS;
    let timeout = Duration::from_millis(requested.min(MAX_MS));
    let script = format!("[Console]::OutputEncoding=[Text.Encoding]::UTF8; {cmd}");

    let joined = tokio::task::spawn_blocking(move || {
        let a: [&OsStr; 4] = ["-NoProfile".as_ref(), "-NonInteractive".as_ref(), "-Command".as_ref(), script.as_ref()];
        job.run("powershell.exe".as_ref(), &a, cwd.as_deref(), timeout, MAX_BYTES)
    })
    .await;
    let out = match joined {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => return io_err("shell", e),
        Err(_) => return fail(ErrorCode::Internal, "shell task panicked", "report this as a host bug"),
    };

    let (stdout, o1) = decode(&out.stdout, out.stdout_truncated);
    let (stderr, o2) = decode(&out.stderr, out.stderr_truncated);
    let mut content = json!({
        "stdout": stdout,
        "stderr": stderr,
        "output_encoding": if o1 || o2 { "oem" } else { "utf8" },
        "exit_code": out.exit_code,
        "timed_out": out.timed_out,
    });
    let flags = [
        ("truncated", out.stdout_truncated || out.stderr_truncated),
        ("background_output_detached", out.pipes_held_open),
        ("timeout_clamped", clamped),
    ];
    for (k, on) in flags {
        if on {
            content[k] = json!(true);
        }
    }
    if let Some(e) = out.read_error {
        content["read_error"] = json!(e);
    }
    if out.timed_out {
        return ToolResult::err_with(
            content,
            ErrorCode::Timeout,
            format!("command timed out after {} ms", timeout.as_millis()),
            Some("partial output is in content; raise timeout_ms (max 600000) or run it in the background".into()),
        );
    }
    ToolResult::ok(content)
}

#[cfg(test)]
mod tests {
    use super::decode;

    #[test]
    fn decode_prefers_utf8_then_oem() {
        assert_eq!(decode("ação".as_bytes(), false), ("ação".to_string(), false));
        // cut-off final UTF-8 char after truncation stays utf8
        assert_eq!(decode(&"aç".as_bytes()[..2], true), ("a".to_string(), false));
        let t = "ação".as_bytes(); // a, then 2-byte ã cut after its first byte
        assert_eq!(decode(&t[..2], true), ("a".to_string(), false));
        assert!(decode(&t[..2], false).1, "untruncated invalid bytes are oem");
        // 0x87 alone is invalid UTF-8; c-cedilla in CP437/CP850
        let (t, oem) = decode(b"a\x87", false);
        assert!(oem && t.starts_with('a') && t.chars().count() == 2);
    }
}
