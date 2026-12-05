use std::io::ErrorKind;
use std::time::Duration;

use agentdesk_session::{Invitation, Packet, RelaySocket};
use futures_util::{SinkExt, StreamExt};
use proto::Frame;
use serde_json::json;
use tokio::{net::TcpListener, sync::mpsc, time::timeout};
use tokio_tungstenite::{accept_async, tungstenite::Message};

async fn local_relay() -> (String, mpsc::UnboundedReceiver<Message>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay = format!("ws://{}", listener.local_addr().unwrap());
    let (witness, events) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut host = accept_async(listener.accept().await.unwrap().0)
            .await
            .unwrap();
        host.send(Message::text(r#"{"type":"nameplate","value":"17"}"#))
            .await
            .unwrap();
        let mut client = accept_async(listener.accept().await.unwrap().0)
            .await
            .unwrap();
        let paired = Message::text(r#"{"type":"paired"}"#);
        host.send(paired.clone()).await.unwrap();
        client.send(paired).await.unwrap();
        loop {
            let forwarded = tokio::select! {
                message = host.next() => match message {
                    Some(Ok(message)) if !message.is_close() => {
                        let _ = witness.send(message.clone());
                        client.send(message).await
                    }
                    _ => break,
                },
                message = client.next() => match message {
                    Some(Ok(message)) if !message.is_close() => {
                        let _ = witness.send(message.clone());
                        host.send(message).await
                    }
                    _ => break,
                },
            };
            if forwarded.is_err() {
                break;
            }
        }
    });
    (relay, events)
}

#[tokio::test]
async fn matching_invitation_establishes_an_encrypted_bidirectional_channel() {
    timeout(Duration::from_secs(10), async {
        let (relay, mut observed) = local_relay().await;
        let mut host = RelaySocket::host(&relay).await.unwrap();
        let invite = Invitation::issue(host.issued_nameplate().await.unwrap()).unwrap();
        let mut client = RelaySocket::client(&relay, &invite).await.unwrap();
        let (host_ready, client_ready) = tokio::join!(host.wait_for_peer(), client.wait_for_peer());
        host_ready.unwrap();
        client_ready.unwrap();
        let (host, client) = tokio::join!(
            host.authenticate(&invite, false),
            client.authenticate(&invite, true)
        );
        let (mut host, mut client) = (host.unwrap(), client.unwrap());

        host.send(&Packet::Accepted).await.unwrap();
        assert_eq!(client.receive().await.unwrap(), Packet::Accepted);
        let marker = "private-diagnostic-fixture";
        let packet = Packet::Tool {
            frame: Frame::Request {
                id: 1,
                tool: "probe".into(),
                args: json!({"fixture":marker}),
            },
        };
        client.send(&packet).await.unwrap();
        assert_eq!(host.receive().await.unwrap(), packet);
        for _ in 0..4 {
            let Message::Binary(ciphertext) = observed.recv().await.unwrap() else {
                panic!("the relay only forwards binary Noise messages after pairing");
            };
            assert!(
                !ciphertext
                    .windows(marker.len())
                    .any(|part| part == marker.as_bytes())
            );
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn relay_pairing_cannot_replace_the_invitation_secret() {
    timeout(Duration::from_secs(10), async {
        let (relay, _) = local_relay().await;
        let mut host = RelaySocket::host(&relay).await.unwrap();
        let code = host.issued_nameplate().await.unwrap();
        let host_invite = Invitation::issue(code.clone()).unwrap();
        let wrong_invite = Invitation::issue(code).unwrap();
        let mut client = RelaySocket::client(&relay, &wrong_invite).await.unwrap();
        let (host_ready, client_ready) = tokio::join!(host.wait_for_peer(), client.wait_for_peer());
        host_ready.unwrap();
        client_ready.unwrap();
        let (host, client) = tokio::join!(
            host.authenticate(&host_invite, false),
            client.authenticate(&wrong_invite, true)
        );
        assert_eq!(host.err().unwrap().kind(), ErrorKind::PermissionDenied);
        assert!(client.is_err());
    })
    .await
    .unwrap();
}
