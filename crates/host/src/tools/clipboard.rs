use proto::{ErrorCode, ToolResult};
use serde_json::{Value, json};

use super::{fail, str_arg};

const HINT: &str = "another app may be holding the clipboard; retry shortly";

pub fn get() -> ToolResult {
    match win::clipboard::get_text() {
        Ok(t) => ToolResult::ok(json!({"text": t})),
        Err(e) => fail(ErrorCode::Io, format!("clipboard read failed: {e}"), HINT),
    }
}

pub fn set(args: &Value) -> ToolResult {
    let text = match str_arg(args, "text") {
        Ok(t) => t,
        Err(e) => return e,
    };
    match win::clipboard::set_text(text) {
        Ok(()) => ToolResult::ok(json!({"ok": true})),
        Err(e) => fail(ErrorCode::Io, format!("clipboard write failed: {e}"), HINT),
    }
}
