#![forbid(unsafe_code)]

pub mod relay;
pub mod tools;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    InvalidArgs,
    NotFound,
    Denied,
    Timeout,
    TooLarge,
    Io,
    Busy,
    Expired,
    ConnectionLost,
    RelayNotLocal,
    Internal,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolError {
    pub code: ErrorCode,
    pub message: String,
    pub hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolResult {
    pub ok: bool,
    pub content: Value,
    pub error: Option<ToolError>,
}

impl ToolResult {
    pub fn ok(content: Value) -> Self {
        Self {
            ok: true,
            content,
            error: None,
        }
    }

    pub fn err(code: ErrorCode, message: impl Into<String>, hint: Option<String>) -> Self {
        Self::err_with(Value::Null, code, message, hint)
    }

    /// Failure that still carries partial content (e.g. shell output before a timeout).
    pub fn err_with(
        content: Value,
        code: ErrorCode,
        message: impl Into<String>,
        hint: Option<String>,
    ) -> Self {
        Self {
            ok: false,
            content,
            error: Some(ToolError {
                code,
                message: message.into(),
                hint,
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t")]
pub enum Frame {
    Request { id: u64, tool: String, args: Value },
    Response { id: u64, result: ToolResult },
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_roundtrip() {
        let f = Frame::Request {
            id: 7,
            tool: "shell".into(),
            args: serde_json::json!({"cmd":"dir"}),
        };
        let s = serde_json::to_string(&f).unwrap();
        assert_eq!(serde_json::from_str::<Frame>(&s).unwrap(), f);
    }
    #[test]
    fn error_code_is_snake_case() {
        assert_eq!(
            serde_json::to_string(&ErrorCode::ConnectionLost).unwrap(),
            "\"connection_lost\""
        );
        assert_eq!(
            serde_json::to_string(&ErrorCode::RelayNotLocal).unwrap(),
            "\"relay_not_local\""
        );
    }
    #[test]
    fn relay_must_be_local_in_phase1() {
        assert!(relay::check_local_relay("ws://127.0.0.1:8787").is_ok());
        assert!(relay::check_local_relay("ws://localhost:8787/v1").is_ok());
        let e = relay::check_local_relay("wss://relay.example.com").unwrap_err();
        assert_eq!(e.code, ErrorCode::RelayNotLocal);
        assert!(relay::check_local_relay("ws://localhost.evil.com").is_err());
        assert!(relay::check_local_relay("ws://127.0.0.1.nip.io").is_err());
        for bad in [
            "ws://localhost@evil.com",
            "http://localhost",
            "not a url",
            "",
            "ws://[::1]",
        ] {
            assert!(relay::check_local_relay(bad).is_err(), "{bad}");
        }
        assert!(relay::check_local_relay("ws://LOCALHOST:8787").is_ok());
        let e = relay::check_local_relay("ws://user:secret@evil.com").unwrap_err();
        assert!(!e.message.contains("secret"));
    }
    #[test]
    fn every_tool_has_object_schema() {
        let tools = tools::host_tools();
        let mut names: Vec<_> = tools.iter().map(|t| t.name).collect();
        names.sort();
        let mut want = vec![
            "probe",
            "shell",
            "fs_list",
            "fs_read",
            "fs_write",
            "fs_delete",
            "fs_move",
            "process_list",
            "process_kill",
            "app_launch",
            "clipboard_get",
            "clipboard_set",
        ];
        want.sort();
        assert_eq!(names, want); // exact set, and sorted equality also proves uniqueness
        for t in tools {
            assert_eq!(t.input_schema["type"], "object", "{}", t.name);
            for k in t.input_schema["required"].as_array().unwrap() {
                assert!(
                    t.input_schema["properties"]
                        .get(k.as_str().unwrap())
                        .is_some(),
                    "{} requires unknown {k}",
                    t.name
                );
            }
        }
    }
    #[test]
    fn err_with_keeps_content_and_error() {
        let r = ToolResult::err_with(
            serde_json::json!({"out":"partial"}),
            ErrorCode::Timeout,
            "too slow",
            Some("raise timeout_ms".into()),
        );
        assert!(!r.ok);
        assert_eq!(r.content["out"], "partial");
        let e = r.error.unwrap();
        assert_eq!(
            (e.code, e.message.as_str(), e.hint.as_deref()),
            (ErrorCode::Timeout, "too slow", Some("raise timeout_ms"))
        );
    }
}
