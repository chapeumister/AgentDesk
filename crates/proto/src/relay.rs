use crate::{ErrorCode, ToolError};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Control {
    Nameplate { value: String },
    Paired,
    PeerGone,
    Busy,
    Expired,
}

/// Phase 1 only talks to a relay on this machine. Returns the validated URL.
pub fn check_local_relay(url: &str) -> Result<url::Url, ToolError> {
    let parsed = url::Url::parse(url).ok();
    let host = parsed.as_ref().and_then(|u| u.host_str());
    let ok_scheme = parsed
        .as_ref()
        .is_some_and(|u| matches!(u.scheme(), "ws" | "wss"));
    if let (Some(u), Some("localhost" | "127.0.0.1"), true) = (&parsed, host, ok_scheme) {
        if !u.username().is_empty() || u.password().is_some() {
            return Err(ToolError {
                code: ErrorCode::RelayNotLocal,
                message: "relay URL must not contain user credentials".into(),
                hint: None,
            });
        }
        return Ok(u.clone());
    }
    // Never echo the raw URL: it can carry userinfo.
    Err(ToolError {
        code: ErrorCode::RelayNotLocal,
        message: format!(
            "relay url is not local: {}",
            host.unwrap_or("<unparseable>")
        ),
        hint: Some("use ws://127.0.0.1:<port> or ws://localhost:<port> in phase 1".into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_controls_match_the_worker_protocol() {
        for (wire, expected) in [
            (
                r#"{"type":"nameplate","value":"7"}"#,
                Control::Nameplate { value: "7".into() },
            ),
            (r#"{"type":"paired"}"#, Control::Paired),
            (r#"{"type":"peer_gone"}"#, Control::PeerGone),
            (r#"{"type":"busy"}"#, Control::Busy),
            (r#"{"type":"expired"}"#, Control::Expired),
        ] {
            assert_eq!(serde_json::from_str::<Control>(wire).unwrap(), expected);
            assert_eq!(serde_json::to_string(&expected).unwrap(), wire);
        }
        assert!(check_local_relay("ws://user:secret@localhost:8787").is_err());
    }
}
