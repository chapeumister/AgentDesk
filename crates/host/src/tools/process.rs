use proto::{ErrorCode, ToolResult};
use serde_json::{Value, json};

use super::{fail, invalid, io_err, str_arg};

pub fn list() -> ToolResult {
    match win::process::list() {
        Ok(v) => ToolResult::ok(Value::Array(
            v.into_iter().map(|p| json!({"pid": p.pid, "exe": p.exe, "memory_kb": p.memory_kb})).collect(),
        )),
        Err(e) => io_err("process_list", e),
    }
}

pub fn kill(args: &Value) -> ToolResult {
    let Some(pid) = args.get("pid").and_then(Value::as_u64).and_then(|p| u32::try_from(p).ok()) else {
        return invalid("`pid` must be a positive integer");
    };
    if pid == 0 {
        return invalid("`pid` must be a positive integer");
    }
    if pid == std::process::id() {
        return fail(ErrorCode::Denied, "refusing to kill the agentdesk host", "choose another process");
    }
    match win::process::kill(pid) {
        Ok(()) => ToolResult::ok(json!({"ok": true})),
        Err(e) => match e.raw_os_error() {
            Some(5) => fail(ErrorCode::Denied, "access denied", "the process is protected or elevated"),
            Some(87) => fail(ErrorCode::NotFound, format!("no process with pid {pid}"), "use process_list to find the pid"),
            _ => io_err("process_kill", e),
        },
    }
}

pub fn launch(args: &Value) -> ToolResult {
    let target = match str_arg(args, "target") {
        Ok(t) => t,
        Err(e) => return e,
    };
    let list = match args.get("args") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(a)) => {
            let mut v = Vec::new();
            for x in a {
                match x.as_str() {
                    Some(s) => v.push(s.to_string()),
                    None => return invalid("`args` must be an array of strings"),
                }
            }
            v
        }
        Some(_) => return invalid("`args` must be an array of strings"),
    };
    match win::shell::launch(target, &list) {
        Ok(pid) => ToolResult::ok(json!({"pid": pid})),
        Err(e) => fail(ErrorCode::Io, format!("launch failed: {e}"), "check the target path or name"),
    }
}
