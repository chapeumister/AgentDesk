use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq)]
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub input_schema: Value,
}

fn spec(
    name: &'static str,
    description: &'static str,
    properties: Value,
    required: &[&str],
) -> ToolSpec {
    ToolSpec {
        name,
        description,
        input_schema: json!({"type": "object", "properties": properties, "required": required}),
    }
}

pub fn host_tools() -> Vec<ToolSpec> {
    vec![
        spec(
            "probe",
            "Report host facts (OS, user, capabilities).",
            json!({"detail": {"type": "array", "items": {"type": "string"}}}),
            &[],
        ),
        spec(
            "shell",
            "Run a shell command and capture its output.",
            json!({
                "cmd": {"type": "string"},
                "cwd": {"type": "string"},
                "timeout_ms": {"type": "integer", "default": 60000, "maximum": 600000}
            }),
            &["cmd"],
        ),
        spec(
            "fs_list",
            "List a directory.",
            json!({"path": {"type": "string"}}),
            &["path"],
        ),
        spec(
            "fs_read",
            "Read a file, optionally a byte range.",
            json!({"path": {"type": "string"}, "offset": {"type": "integer"}, "length": {"type": "integer"}}),
            &["path"],
        ),
        spec(
            "fs_write",
            "Write a file.",
            json!({
                "path": {"type": "string"},
                "content": {"type": "string"},
                "encoding": {"type": "string", "enum": ["utf8", "base64"]},
                "overwrite": {"type": "boolean"}
            }),
            &["path", "content"],
        ),
        spec(
            "fs_delete",
            "Delete a file or directory.",
            json!({"path": {"type": "string"}, "recursive": {"type": "boolean"}}),
            &["path"],
        ),
        spec(
            "fs_move",
            "Move or rename a file or directory.",
            json!({"from": {"type": "string"}, "to": {"type": "string"}}),
            &["from", "to"],
        ),
        spec("process_list", "List running processes.", json!({}), &[]),
        spec(
            "process_kill",
            "Kill a process by pid.",
            json!({"pid": {"type": "integer"}}),
            &["pid"],
        ),
        spec(
            "app_launch",
            "Launch an application or open a target.",
            json!({"target": {"type": "string"}, "args": {"type": "array", "items": {"type": "string"}}}),
            &["target"],
        ),
        spec("clipboard_get", "Read the clipboard text.", json!({}), &[]),
        spec(
            "clipboard_set",
            "Set the clipboard text.",
            json!({"text": {"type": "string"}}),
            &["text"],
        ),
    ]
}
