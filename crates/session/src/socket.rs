use std::io::{self, ErrorKind};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use proto::relay::Control;
use snow::{Builder, TransportState};
use tokio::{
    net::{TcpListener, TcpStream},
    time::timeout,
};
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, accept_hdr_async_with_config,
    client_async_tls_with_config, client_async_with_config,
    tungstenite::{
        Message,
        handshake::server::{ErrorResponse, Request, Response},
        http::StatusCode,
        protocol::WebSocketConfig,
    },
};
use zeroize::Zeroizing;

use crate::{DirectAddress, Invitation, Packet, RelayEndpoint, SessionEndpoint};

const NOISE: &str = "Noise_NNpsk0_25519_ChaChaPoly_BLAKE2s";
const HANDSHAKE_LIMIT: usize = 1024;
const WIRE_LIMIT: usize = 16 * 1024;
const AUTH_TAG_LEN: usize = 16;
const IO_TIMEOUT: Duration = Duration::from_secs(5);
const DIRECT_PATH: &str = "/agentdesk/direct-v1";

type WebSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;

fn socket_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(WIRE_LIMIT))
        .max_frame_size(Some(WIRE_LIMIT))
        .write_buffer_size(0)
        .max_write_buffer_size(WIRE_LIMIT * 2)
}

impl SessionEndpoint {
    pub async fn connect(&self, invite: &Invitation) -> io::Result<Channel> {
        match self {
            Self::Relay(relay) => {
                let mut socket = RelaySocket::client_at(relay, invite).await?;
                socket.wait_for_peer().await?;
                socket.authenticate(invite, true).await
            }
            Self::Direct(address) => {
                if !invite.is_remote() {
                    return Err(io::Error::new(
                        ErrorKind::InvalidInput,
                        "direct sessions need an opaque invitation",
                    ));
                }
                let socket = timeout(IO_TIMEOUT, async {
                    let stream = TcpStream::connect(address.0).await?;
                    stream.set_nodelay(true)?;
                    let url = format!("ws://{}{DIRECT_PATH}", address.0);
                    client_async_with_config(
                        url,
                        MaybeTlsStream::Plain(stream),
                        Some(socket_config()),
                    )
                    .await
                    .map(|(socket, _)| RelaySocket(socket))
                    .map_err(network)
                })
                .await??;
                socket
                    .authenticate_in(invite, true, "AgentDesk/direct/1")
                    .await
            }
        }
    }
}

pub struct DirectListener(TcpListener);

impl DirectListener {
    pub async fn bind(address: DirectAddress) -> io::Result<Self> {
        TcpListener::bind(address.0).await.map(Self)
    }

    pub fn issue_invitation(&self) -> io::Result<Invitation> {
        Invitation::issue_opaque()
    }

    /// Keep the invitation open for the operator until an authenticated peer
    /// arrives. The host owns the overall deadline and emergency cancellation.
    pub async fn accept(self, invite: &Invitation) -> io::Result<Channel> {
        loop {
            let (stream, _) = self.0.accept().await?;
            let attempt = timeout(IO_TIMEOUT, async {
                stream.set_nodelay(true)?;
                let socket = accept_hdr_async_with_config(
                    MaybeTlsStream::Plain(stream),
                    |request: &Request, response: Response| {
                        if request.uri().path_and_query().map(|value| value.as_str())
                            == Some(DIRECT_PATH)
                            && !request.headers().contains_key("origin")
                        {
                            Ok(response)
                        } else {
                            let mut refusal = ErrorResponse::new(None);
                            *refusal.status_mut() = StatusCode::FORBIDDEN;
                            Err(refusal)
                        }
                    },
                    Some(socket_config()),
                )
                .await
                .map_err(network)?;
                RelaySocket(socket)
                    .authenticate_in(invite, false, "AgentDesk/direct/1")
                    .await
            })
            .await;
            if let Ok(Ok(channel)) = attempt {
                return Ok(channel);
            }
        }
    }
}

pub fn validate_relay(relay: &str) -> io::Result<()> {
    RelayEndpoint::local(relay).map(|_| ())
}

fn protocol() -> io::Error {
    io::Error::new(ErrorKind::InvalidData, "invalid AgentDesk session message")
}

fn disconnected() -> io::Error {
    io::Error::new(ErrorKind::ConnectionAborted, "AgentDesk session closed")
}

fn network(error: tokio_tungstenite::tungstenite::Error) -> io::Error {
    match error {
        tokio_tungstenite::tungstenite::Error::Io(error) => error,
        _ => io::Error::other("AgentDesk WebSocket failed"),
    }
}

pub struct RelaySocket(WebSocket);

impl RelaySocket {
    async fn open(relay: &RelayEndpoint, path: &str) -> io::Result<Self> {
        Self::open_with_connector(relay, path, None).await
    }

    async fn open_with_connector(
        relay: &RelayEndpoint,
        path: &str,
        connector: Option<Connector>,
    ) -> io::Result<Self> {
        let mut url = relay.url.clone();
        let port = url.port_or_known_default().ok_or_else(protocol)?;
        url.set_path(path);
        url.set_query(None);
        url.set_fragment(None);
        let socket = timeout(IO_TIMEOUT, async {
            let tcp = TcpStream::connect((relay.socket_host(), port)).await?;
            tcp.set_nodelay(true)?;
            client_async_tls_with_config(url.as_str(), tcp, Some(socket_config()), connector)
                .await
                .map(|(socket, _)| socket)
                .map_err(network)
        })
        .await??;
        Ok(Self(socket))
    }

    pub async fn host(relay: &str) -> io::Result<Self> {
        Self::open(&RelayEndpoint::local(relay)?, "/v1/host").await
    }

    pub async fn client(relay: &str, invite: &Invitation) -> io::Result<Self> {
        Self::client_at(&RelayEndpoint::local(relay)?, invite).await
    }

    pub async fn issue_at(relay: &RelayEndpoint) -> io::Result<(Self, Invitation)> {
        if relay.is_remote() {
            let invite = Invitation::issue_opaque()?;
            let path = format!("/v2/host/{}", invite.nameplate());
            let mut socket = Self::open(relay, &path).await?;
            if socket.issued_nameplate().await? != invite.nameplate() {
                return Err(protocol());
            }
            Ok((socket, invite))
        } else {
            let mut socket = Self::open(relay, "/v1/host").await?;
            let invite = Invitation::issue(socket.issued_nameplate().await?)?;
            Ok((socket, invite))
        }
    }

    pub async fn client_at(relay: &RelayEndpoint, invite: &Invitation) -> io::Result<Self> {
        if relay.is_remote() != invite.is_remote() {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "invitation does not match the configured relay mode",
            ));
        }
        let version = if relay.is_remote() { "v2" } else { "v1" };
        Self::open(relay, &format!("/{version}/client/{}", invite.nameplate())).await
    }

    pub async fn issued_nameplate(&mut self) -> io::Result<String> {
        match timeout(IO_TIMEOUT, self.control()).await?? {
            Control::Nameplate { value } => Ok(value),
            _ => Err(protocol()),
        }
    }

    pub async fn wait_for_peer(&mut self) -> io::Result<()> {
        match self.control().await? {
            Control::Paired => Ok(()),
            _ => Err(protocol()),
        }
    }

    async fn control(&mut self) -> io::Result<Control> {
        let Message::Text(text) = self.next().await? else {
            return Err(protocol());
        };
        let control = serde_json::from_str(&text).map_err(|_| protocol())?;
        match control {
            Control::PeerGone => Err(disconnected()),
            Control::Expired => Err(io::Error::new(ErrorKind::NotFound, "invitation expired")),
            Control::Busy => Err(io::Error::new(ErrorKind::WouldBlock, "host is busy")),
            other => Ok(other),
        }
    }

    async fn next(&mut self) -> io::Result<Message> {
        loop {
            match self.0.next().await.transpose().map_err(network)? {
                Some(message @ (Message::Text(_) | Message::Binary(_))) => return Ok(message),
                Some(Message::Close(_)) | None => return Err(disconnected()),
                Some(_) => {}
            }
        }
    }

    async fn recv_binary(&mut self) -> io::Result<tokio_tungstenite::tungstenite::Bytes> {
        match self.next().await? {
            Message::Binary(data) => Ok(data),
            Message::Text(text)
                if matches!(
                    serde_json::from_str::<Control>(&text),
                    Ok(Control::PeerGone | Control::Expired)
                ) =>
            {
                Err(disconnected())
            }
            _ => Err(protocol()),
        }
    }

    async fn send_binary(&mut self, data: Vec<u8>) -> io::Result<()> {
        timeout(IO_TIMEOUT, self.0.send(Message::Binary(data.into())))
            .await?
            .map_err(network)
    }

    pub async fn authenticate(self, invite: &Invitation, initiator: bool) -> io::Result<Channel> {
        self.authenticate_in(invite, initiator, "AgentDesk/1").await
    }

    async fn authenticate_in(
        mut self,
        invite: &Invitation,
        initiator: bool,
        domain: &str,
    ) -> io::Result<Channel> {
        let build_error = |_| io::Error::other("could not start AgentDesk authentication");
        let auth_error = |_| {
            io::Error::new(
                ErrorKind::PermissionDenied,
                "invitation authentication failed",
            )
        };
        let prologue = format!("{domain}/{}", invite.nameplate());
        let builder = Builder::new(
            NOISE
                .parse()
                .map_err(|_| io::Error::other("invalid built-in Noise suite"))?,
        );
        let builder = builder.prologue(prologue.as_bytes()).map_err(build_error)?;
        let builder = builder.psk(0, invite.secret()).map_err(build_error)?;
        let mut handshake = if initiator {
            builder.build_initiator()
        } else {
            builder.build_responder()
        }
        .map_err(build_error)?;
        timeout(IO_TIMEOUT, async {
            let mut output = vec![0; HANDSHAKE_LIMIT];
            if initiator {
                let len = handshake
                    .write_message(&[], &mut output)
                    .map_err(auth_error)?;
                self.send_binary(output[..len].to_vec()).await?;
            }
            let input = self.recv_binary().await?;
            if input.len() > HANDSHAKE_LIMIT
                || handshake
                    .read_message(&input, &mut output)
                    .map_err(auth_error)?
                    != 0
            {
                return Err(protocol());
            }
            if !initiator {
                let len = handshake
                    .write_message(&[], &mut output)
                    .map_err(auth_error)?;
                output.truncate(len);
                self.send_binary(output).await?;
            }
            Ok::<(), io::Error>(())
        })
        .await??;
        let state = handshake.into_transport_mode().map_err(auth_error)?;
        Ok(Channel { relay: self, state })
    }
}

pub struct Channel {
    relay: RelaySocket,
    state: TransportState,
}

impl Channel {
    pub async fn receive(&mut self) -> io::Result<Packet> {
        let encrypted = self.relay.recv_binary().await?;
        if !(AUTH_TAG_LEN..=WIRE_LIMIT).contains(&encrypted.len()) {
            return Err(protocol());
        }
        let mut message = Zeroizing::new(vec![0; encrypted.len() - AUTH_TAG_LEN]);
        let len = self
            .state
            .read_message(&encrypted, &mut message)
            .map_err(|_| protocol())?;
        serde_json::from_slice(&message[..len]).map_err(|_| protocol())
    }

    pub async fn send(&mut self, packet: &Packet) -> io::Result<()> {
        let json = Zeroizing::new(serde_json::to_vec(packet)?);
        if json.len() > WIRE_LIMIT - AUTH_TAG_LEN {
            return Err(protocol());
        }
        let mut encrypted = vec![0; json.len() + AUTH_TAG_LEN];
        let len = self
            .state
            .write_message(&json, &mut encrypted)
            .map_err(|_| protocol())?;
        encrypted.truncate(len);
        self.relay.send_binary(encrypted).await
    }

    pub async fn close(mut self) {
        let _ = timeout(IO_TIMEOUT, self.relay.0.close(None)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::{ClientConfig, RootCertStore, ServerConfig, pki_types::PrivatePkcs8KeyDer};
    use std::sync::Arc;
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;
    use tokio_tungstenite::{
        accept_hdr_async,
        tungstenite::handshake::server::{Request, Response},
    };

    #[tokio::test]
    async fn direct_listener_requires_the_invitation_and_accepts_a_retry() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = SessionEndpoint::Direct(DirectAddress(listener.local_addr().unwrap()));
        let listener = DirectListener(listener);
        let valid = listener.issue_invitation().unwrap();
        let wrong = listener.issue_invitation().unwrap();
        let host = async {
            let mut channel = listener.accept(&valid).await.unwrap();
            channel.send(&Packet::Accepted).await.unwrap();
            assert_eq!(channel.receive().await.unwrap(), Packet::Denied);
        };
        let client = async {
            assert!(endpoint.connect(&wrong).await.is_err());
            let mut channel = endpoint.connect(&valid).await.unwrap();
            assert_eq!(channel.receive().await.unwrap(), Packet::Accepted);
            channel.send(&Packet::Denied).await.unwrap();
        };
        timeout(Duration::from_secs(12), async {
            tokio::join!(host, client);
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn remote_websocket_validates_the_tls_chain_and_uses_the_opaque_route() {
        let fixture = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
        let certificate = fixture.cert.der().clone();
        let key = PrivatePkcs8KeyDer::from(fixture.key_pair.serialize_der()).into();
        let server = ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![certificate.clone()], key)
            .unwrap();
        let tls = TlsAcceptor::from(Arc::new(server));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint =
            RelayEndpoint::remote(&format!("wss://{}", listener.local_addr().unwrap())).unwrap();
        let locator = "rABCDEFGHIJKLMNOPQRSTUVWX";
        let route = format!("/v2/host/{locator}");
        let expected_route = route.clone();
        let responder = tokio::spawn(async move {
            let rejected = listener.accept().await.unwrap().0;
            assert!(
                tls.accept(rejected).await.is_err(),
                "an untrusted certificate must fail"
            );

            let accepted = listener.accept().await.unwrap().0;
            let stream = tls.accept(accepted).await.unwrap();
            let mut socket = accept_hdr_async(stream, |request: &Request, response: Response| {
                assert_eq!(request.uri().path(), expected_route);
                assert!(request.uri().query().is_none());
                Ok(response)
            })
            .await
            .unwrap();
            let control = Control::Nameplate {
                value: locator.into(),
            };
            socket
                .send(Message::text(serde_json::to_string(&control).unwrap()))
                .await
                .unwrap();
        });

        assert!(RelaySocket::open(&endpoint, &route).await.is_err());
        // Trust this generated certificate only inside this isolated fixture.
        let mut roots = RootCertStore::empty();
        roots.add(certificate).unwrap();
        let client = ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let connector = Connector::Rustls(Arc::new(client));
        let mut socket = RelaySocket::open_with_connector(&endpoint, &route, Some(connector))
            .await
            .unwrap();
        assert_eq!(socket.issued_nameplate().await.unwrap(), locator);
        responder.await.unwrap();
    }
}
