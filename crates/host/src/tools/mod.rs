//! Layer-1 tool dispatcher. Every failure is a fixed `ErrorCode` + message + hint.
mod clipboard;
mod fs;
mod process;
mod shell;

use std::io;
use std::sync::Arc;

use proto::{ErrorCode, ToolResult};
use serde_json::Value;
use win::job::SessionJob;

pub(crate) fn fail(code: ErrorCode, msg: impl Into<String>, hint: &str) -> ToolResult {
    ToolResult::err(code, msg, Some(hint.to_string()))
}

pub(crate) fn invalid(msg: impl Into<String>) -> ToolResult {
    fail(ErrorCode::InvalidArgs, msg, "check the tool's input schema")
}

pub(crate) fn io_err(what: &str, e: io::Error) -> ToolResult {
    match e.kind() {
        io::ErrorKind::NotFound => fail(ErrorCode::NotFound, format!("{what}: not found"), "check the path exists"),
        io::ErrorKind::PermissionDenied => fail(ErrorCode::Denied, format!("{what}: access denied"), "the host user lacks permission"),
        _ => fail(ErrorCode::Io, format!("{what}: {e}"), "the OS rejected the operation"),
    }
}

pub(crate) fn str_arg<'a>(args: &'a Value, key: &str) -> Result<&'a str, ToolResult> {
    match args.get(key) {
        Some(Value::String(s)) => Ok(s),
        Some(_) => Err(invalid(format!("`{key}` must be a string"))),
        None => Err(invalid(format!("missing required argument `{key}`"))),
    }
}

pub(crate) fn opt_u64(args: &Value, key: &str) -> Result<Option<u64>, ToolResult> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_u64().map(Some).ok_or_else(|| invalid(format!("`{key}` must be a non-negative integer"))),
    }
}

pub(crate) fn opt_bool(args: &Value, key: &str) -> Result<bool, ToolResult> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(invalid(format!("`{key}` must be a boolean"))),
    }
}

async fn blocking(f: impl FnOnce() -> ToolResult + Send + 'static) -> ToolResult {
    tokio::task::spawn_blocking(f)
        .await
        .unwrap_or_else(|_| fail(ErrorCode::Internal, "tool panicked", "report this as a host bug"))
}

pub async fn dispatch(job: Arc<SessionJob>, tool: &str, args: Value) -> ToolResult {
    match tool {
        "shell" => shell::run(job, args).await,
        "fs_list" => blocking(move || fs::list(&args)).await,
        "fs_read" => blocking(move || fs::read(&args)).await,
        "fs_write" => blocking(move || fs::write(&args)).await,
        "fs_delete" => blocking(move || fs::delete(&args)).await,
        "fs_move" => blocking(move || fs::mv(&args)).await,
        "process_list" => blocking(process::list).await,
        "process_kill" => blocking(move || process::kill(&args)).await,
        "app_launch" => blocking(move || process::launch(&args)).await,
        "clipboard_get" => blocking(clipboard::get).await,
        "clipboard_set" => blocking(move || clipboard::set(&args)).await,
        other => invalid(format!("unknown tool `{other}`")),
    }
}
