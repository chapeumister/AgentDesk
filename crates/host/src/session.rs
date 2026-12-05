use std::future::Future;
use std::io::{self, ErrorKind};
use std::time::Duration;

use agentdesk_session::{
    Channel, DirectListener, Packet, RelayEndpoint, RelaySocket, SessionEndpoint,
};
use chainlog::{ActionLog, digest};
use proto::{ErrorCode, Frame, ToolResult};
use serde_json::json;
use win::view::SelectedWindow;

const INVITATION_TTL: Duration = Duration::from_secs(10 * 60);
const CONSENT_TTL: Duration = Duration::from_secs(60);
const SESSION_TTL: Duration = Duration::from_secs(30 * 60);
const PREVIEW_TTL: Duration = Duration::from_secs(3);

pub struct WindowShare {
    pub window: SelectedWindow,
    pub preview: bool,
}

/// Serve one read-only session. A successful pairing proves possession of the
/// invitation. Only the separately supplied local decision grants access.
pub async fn serve(
    relay_url: &str,
    log: ActionLog,
    publish_invitation: impl FnOnce(&str) -> io::Result<()>,
    operator_decision: impl Future<Output = io::Result<bool>>,
    operator_revoked: impl Future<Output = ()>,
) -> io::Result<()> {
    let relay = RelayEndpoint::local(relay_url)?;
    serve_at(
        &relay,
        log,
        publish_invitation,
        operator_decision,
        operator_revoked,
    )
    .await
}

pub async fn serve_at(
    relay: &RelayEndpoint,
    log: ActionLog,
    publish_invitation: impl FnOnce(&str) -> io::Result<()>,
    operator_decision: impl Future<Output = io::Result<bool>>,
    operator_revoked: impl Future<Output = ()>,
) -> io::Result<()> {
    serve_with_window(
        relay,
        log,
        None,
        publish_invitation,
        operator_decision,
        operator_revoked,
    )
    .await
}

pub async fn serve_with_window(
    relay: &RelayEndpoint,
    log: ActionLog,
    selected_window: Option<SelectedWindow>,
    publish_invitation: impl FnOnce(&str) -> io::Result<()>,
    operator_decision: impl Future<Output = io::Result<bool>>,
    operator_revoked: impl Future<Output = ()>,
) -> io::Result<()> {
    serve_controlled(
        relay,
        log,
        selected_window.map(|window| WindowShare {
            window,
            preview: false,
        }),
        publish_invitation,
        operator_decision,
        operator_revoked,
        std::future::pending(),
    )
    .await
}

pub async fn serve_controlled(
    relay: &RelayEndpoint,
    log: ActionLog,
    selected_window: Option<WindowShare>,
    publish_invitation: impl FnOnce(&str) -> io::Result<()>,
    operator_decision: impl Future<Output = io::Result<bool>>,
    operator_revoked: impl Future<Output = ()>,
    emergency_stop: impl Future<Output = ()>,
) -> io::Result<()> {
    serve_endpoint(
        &SessionEndpoint::Relay(relay.clone()),
        log,
        selected_window,
        publish_invitation,
        operator_decision,
        operator_revoked,
        emergency_stop,
    )
    .await
}

pub async fn serve_endpoint(
    endpoint: &SessionEndpoint,
    mut log: ActionLog,
    selected_window: Option<WindowShare>,
    publish_invitation: impl FnOnce(&str) -> io::Result<()>,
    operator_decision: impl Future<Output = io::Result<bool>>,
    operator_revoked: impl Future<Output = ()>,
    emergency_stop: impl Future<Output = ()>,
) -> io::Result<()> {
    tokio::pin!(emergency_stop);
    let connect = async {
        match endpoint {
            SessionEndpoint::Relay(relay) => {
                let (mut socket, invite) = RelaySocket::issue_at(relay).await?;
                publish_invitation(&invite.code())?;
                tokio::time::timeout(INVITATION_TTL, socket.wait_for_peer()).await??;
                socket.authenticate(&invite, false).await
            }
            SessionEndpoint::Direct(address) => {
                let listener = DirectListener::bind(*address).await?;
                let invite = listener.issue_invitation()?;
                publish_invitation(&invite.code())?;
                tokio::time::timeout(INVITATION_TTL, listener.accept(&invite)).await?
            }
        }
    };
    let mut channel = tokio::select! {
        biased;
        () = &mut emergency_stop => return record_end(&mut log, "local_emergency"),
        result = connect => result?,
    };

    let scope = match &selected_window {
        Some(share) if share.preview => "probe_tree_and_selected_window_preview",
        Some(_) => "probe_and_selected_window",
        None => "probe",
    };
    let consent_seq = log.intent(0, "session.consent", &json!({"scope":scope}))?;
    let mut locally_stopped = false;
    let decision = tokio::time::timeout(CONSENT_TTL, async {
        tokio::select! {
            biased;
            () = &mut emergency_stop => {
                locally_stopped = true;
                Ok(false)
            }
            incoming = channel.receive() => {
                match incoming {
                    Ok(_) => Err(io::Error::new(ErrorKind::InvalidData, "traffic before local approval")),
                    Err(error) => Err(error),
                }
            }
            decision = operator_decision => decision,
        }
    }).await;
    let approved = matches!(decision, Ok(Ok(true)));
    let status = match &decision {
        Ok(Ok(true)) => "accepted",
        Ok(Ok(false)) if locally_stopped => "local_emergency",
        Ok(Ok(false)) => "refused",
        Ok(Err(_)) => "interrupted",
        Err(_) => "expired",
    };
    log.result(consent_seq, digest(status.as_bytes()))?;
    if !approved {
        if !matches!(decision, Ok(Err(_))) {
            channel.send(&Packet::Denied).await?;
        }
        channel.close().await;
        return match decision {
            Ok(Err(error)) if error.kind() != ErrorKind::ConnectionAborted => Err(error),
            _ => Ok(()),
        };
    }
    let accepted = tokio::select! {
        biased;
        () = &mut emergency_stop => false,
        result = channel.send(&Packet::Accepted) => { result?; true }
    };
    if !accepted {
        channel.close().await;
        return record_end(&mut log, "local_emergency");
    }
    let (reason, result) = tokio::select! {
        biased;
        () = &mut emergency_stop => ("local_emergency", Ok(())),
        () = operator_revoked => ("local_revocation", Ok(())),
        result = tokio::time::timeout(SESSION_TTL, run_requests(&mut channel, &mut log, selected_window.as_ref())) => {
            match result {
                Ok(Err(error)) if error.kind() == ErrorKind::ConnectionAborted => ("peer_left", Ok(())),
                Ok(result) => ("channel_closed", result),
                Err(_) => ("expired", Ok(())),
            }
        }
    };
    channel.close().await;
    record_end(&mut log, reason)?;
    result
}

fn record_end(log: &mut ActionLog, reason: &str) -> io::Result<()> {
    let end = log.intent(0, "session.end", &json!({"reason": reason}))?;
    log.result(end, digest(reason.as_bytes()))?;
    Ok(())
}

async fn run_requests(
    channel: &mut Channel,
    log: &mut ActionLog,
    selected_window: Option<&WindowShare>,
) -> io::Result<()> {
    let mut last_id = 0;
    loop {
        let Packet::Tool {
            frame: Frame::Request { id, tool, args },
        } = channel.receive().await?
        else {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "expected an AgentDesk request",
            ));
        };
        if id <= last_id {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "request ID did not advance",
            ));
        }
        last_id = id;
        let operation = match tool.as_str() {
            "probe" => Some(Diagnostic::Probe),
            "window_tree" => {
                selected_window.map(|share| Diagnostic::WindowTree(share.window.clone()))
            }
            "window_preview" => selected_window
                .filter(|share| share.preview)
                .map(|share| Diagnostic::WindowPreview(share.window.clone())),
            _ => None,
        };
        let eligible = operation.is_some();
        let valid_args = args.as_object().is_some_and(|object| object.is_empty());
        let result = if let Some(operation) = operation.filter(|_| valid_args) {
            let seq = log.intent(id, &tool, &json!({}))?;
            let result = operation.run().await?;
            log.result(seq, digest(&serde_json::to_vec(&result)?))?;
            result
        } else {
            let result = if eligible {
                ToolResult::err(
                    ErrorCode::InvalidArgs,
                    "diagnostics expect an empty argument object",
                    None,
                )
            } else {
                ToolResult::err(
                    ErrorCode::Denied,
                    "tool is outside the approved session scope",
                    None,
                )
            };
            // Retain the decision without writing arbitrary unsolicited inputs to disk.
            let seq = log.intent(id, "session.rejected_request", &json!({}))?;
            log.result(seq, digest(&serde_json::to_vec(&result)?))?;
            result
        };
        channel
            .send(&Packet::Tool {
                frame: Frame::Response { id, result },
            })
            .await?;
    }
}

enum Diagnostic {
    Probe,
    WindowTree(SelectedWindow),
    WindowPreview(SelectedWindow),
}

impl Diagnostic {
    async fn run(self) -> io::Result<ToolResult> {
        if matches!(&self, Self::WindowPreview(_)) {
            // A window renderer may hang. Close this session on a preview
            // timeout instead of allowing it to queue further captures.
            let (send, receive) = tokio::sync::oneshot::channel();
            std::thread::Builder::new().spawn(move || {
                let _ = send.send(self.collect());
            })?;
            return tokio::time::timeout(PREVIEW_TTL, receive)
                .await?
                .map_err(io::Error::other);
        }
        Ok(tokio::task::spawn_blocking(move || self.collect())
            .await
            .unwrap_or_else(|_| ToolResult::err(ErrorCode::Internal, "diagnostics failed", None)))
    }

    fn collect(self) -> ToolResult {
        match self {
            Self::WindowPreview(window) => crate::window_preview::collect(&window),
            Self::Probe => {
                ToolResult::ok(json!({"card":crate::probe::render(&crate::probe::collect(None))}))
            }
            Self::WindowTree(window) => match window.snapshot() {
                Ok(snapshot) => ToolResult::ok(json!({
                    "app": snapshot.app,
                    "controls": snapshot.controls.into_iter().map(|node| json!({
                        "depth": node.depth,
                        "control_type": node.control_type,
                        "label": node.label,
                        "protected": node.protected,
                    })).collect::<Vec<_>>(),
                    "max_depth": 3,
                    "truncated": snapshot.truncated,
                })),
                Err(error) if error.kind() == ErrorKind::PermissionDenied => ToolResult::err(
                    ErrorCode::Denied,
                    "the approved window is no longer available in the foreground",
                    Some("ask the local operator to focus the original window".into()),
                ),
                Err(_) => ToolResult::err(
                    ErrorCode::Io,
                    "could not read the selected window controls",
                    None,
                ),
            },
        }
    }
}
