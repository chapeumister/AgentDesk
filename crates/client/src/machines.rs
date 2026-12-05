use std::collections::BTreeMap;
use std::future::Future;
use std::io::{self, ErrorKind};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agentdesk_session::{Channel, Invitation, Packet, RelayEndpoint, RelaySocket};
use proto::{ErrorCode, Frame, ToolResult};
use serde_json::json;
use tokio::sync::{Mutex, mpsc, oneshot};

const CONNECT_TTL: Duration = Duration::from_secs(75);
const CALL_TTL: Duration = Duration::from_secs(10);

pub async fn connect_channel(relay: &RelayEndpoint, invite: Invitation) -> io::Result<Channel> {
    tokio::time::timeout(CONNECT_TTL, async {
        let mut relay = RelaySocket::client_at(relay, &invite).await?;
        relay.wait_for_peer().await?;
        let mut channel = relay.authenticate(&invite, true).await?;
        drop(invite);
        match channel.receive().await? {
            Packet::Accepted => Ok(channel),
            Packet::Denied => Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "local operator denied the session",
            )),
            _ => Err(io::Error::new(
                ErrorKind::InvalidData,
                "expected the local operator's decision",
            )),
        }
    })
    .await?
}

#[derive(Default)]
pub struct Machines(Mutex<BTreeMap<String, Machine>>);

#[derive(serde::Serialize)]
pub struct MachineSummary {
    pub machine: String,
    connected_since: u64,
}

#[derive(Clone, Copy)]
pub enum Diagnostic {
    System,
    WindowTree,
    WindowPreview,
}

impl Diagnostic {
    pub fn tool(self) -> &'static str {
        match self {
            Self::System => "probe",
            Self::WindowTree => "window_tree",
            Self::WindowPreview => "window_preview",
        }
    }
}

struct Request {
    diagnostic: Diagnostic,
    reply: oneshot::Sender<ToolResult>,
}

struct Machine {
    probes: mpsc::Sender<Request>,
    connected_since: u64,
    stop: oneshot::Sender<()>,
    closed: oneshot::Receiver<()>,
}

impl Machines {
    pub async fn exists(&self, label: &str) -> bool {
        self.0
            .lock()
            .await
            .get(label)
            .is_some_and(|machine| !machine.probes.is_closed())
    }

    pub async fn insert(
        &self,
        label: String,
        channel: Channel,
        before_publish: impl Future<Output = io::Result<()>>,
    ) -> io::Result<()> {
        let mut machines = self.0.lock().await;
        if machines
            .get(&label)
            .is_some_and(|machine| !machine.probes.is_closed())
        {
            return Err(io::Error::new(
                ErrorKind::AlreadyExists,
                "machine label is already connected",
            ));
        }
        let connected_since = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_secs();
        before_publish.await?;
        let (tx, rx) = mpsc::channel(4);
        let (stop, stopping) = oneshot::channel();
        let (done, closed) = oneshot::channel();
        machines.insert(
            label,
            Machine {
                probes: tx,
                connected_since,
                stop,
                closed,
            },
        );
        tokio::spawn(worker(channel, rx, stopping, done));
        Ok(())
    }

    pub async fn list(&self) -> Vec<MachineSummary> {
        let mut machines = self.0.lock().await;
        machines.retain(|_, machine| !machine.probes.is_closed());
        machines
            .iter()
            .map(|(label, machine)| MachineSummary {
                machine: label.clone(),
                connected_since: machine.connected_since,
            })
            .collect()
    }

    pub async fn probe(&self, label: &str, diagnostic: Diagnostic) -> ToolResult {
        let tx = self
            .0
            .lock()
            .await
            .get(label)
            .map(|machine| machine.probes.clone());
        let Some(tx) = tx else {
            return ToolResult::err(ErrorCode::NotFound, "machine is not connected", None);
        };
        let (response_tx, response_rx) = oneshot::channel();
        if let Err(error) = tx.try_send(Request {
            diagnostic,
            reply: response_tx,
        }) {
            return match error {
                mpsc::error::TrySendError::Closed(_) => connection_lost(),
                mpsc::error::TrySendError::Full(_) => ToolResult::err(
                    ErrorCode::Busy,
                    "machine already has several pending diagnostics",
                    None,
                ),
            };
        }
        drop(tx);
        response_rx.await.unwrap_or_else(|_| connection_lost())
    }

    pub async fn disconnect(&self, label: &str) -> bool {
        let machine = self.0.lock().await.remove(label);
        let Some(machine) = machine else { return false };
        let _ = machine.stop.send(());
        let _ = machine.closed.await;
        true
    }
}

async fn worker(
    mut channel: Channel,
    mut requests: mpsc::Receiver<Request>,
    mut stopping: oneshot::Receiver<()>,
    done: oneshot::Sender<()>,
) {
    let mut id = 0u64;
    loop {
        let Request { diagnostic, reply } = tokio::select! {
            biased;
            _ = &mut stopping => break,
            _ = channel.receive() => break, // A host never initiates application messages.
            request = requests.recv() => match request {
                Some(reply) => reply,
                None => break,
            },
        };
        if reply.is_closed() {
            continue;
        }
        let Some(next_id) = id.checked_add(1) else {
            break;
        };
        id = next_id;
        let result = tokio::select! {
            biased;
            _ = &mut stopping => break,
            result = tokio::time::timeout(CALL_TTL, exchange(&mut channel, id, diagnostic)) => result,
        };
        let outcome = match result {
            Ok(Ok(result)) => {
                let _ = reply.send(result);
                continue;
            }
            Ok(Err(_)) => connection_lost(),
            Err(_) => ToolResult::err(
                ErrorCode::Timeout,
                "host did not finish the diagnostic in time",
                None,
            ),
        };
        let _ = reply.send(outcome);
        break;
    }
    requests.close();
    channel.close().await;
    let _ = done.send(());
}

async fn exchange(
    channel: &mut Channel,
    id: u64,
    diagnostic: Diagnostic,
) -> io::Result<ToolResult> {
    channel
        .send(&Packet::Tool {
            frame: Frame::Request {
                id,
                tool: diagnostic.tool().into(),
                args: json!({}),
            },
        })
        .await?;
    match channel.receive().await? {
        Packet::Tool {
            frame:
                Frame::Response {
                    id: response_id,
                    result,
                },
        } if id == response_id => Ok(result),
        _ => Err(io::Error::new(
            ErrorKind::InvalidData,
            "response does not match the diagnostic request",
        )),
    }
}

fn connection_lost() -> ToolResult {
    ToolResult::err(ErrorCode::ConnectionLost, "host session was closed", None)
}
