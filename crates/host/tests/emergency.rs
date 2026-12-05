#![cfg(windows)]

use std::future::{pending, ready};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agentdesk_session::{Invitation, Packet, RelayEndpoint, RelaySocket};
use chainlog::{ActionLog, verify};
use tokio::{sync::oneshot, time::timeout};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        Self(std::env::temp_dir().join(format!(
            "agentdesk-emergency-{}-{stamp}.jsonl",
            std::process::id()
        )))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[tokio::test]
async fn a_pending_emergency_prevents_publishing_an_invitation() {
    let fixture = Fixture::new();
    let log = ActionLog::open(&fixture.0).unwrap();
    let endpoint = RelayEndpoint::local("ws://127.0.0.1:1").unwrap();
    host::session::serve_controlled(
        &endpoint,
        log,
        None,
        |_| panic!("stopped host must not publish a new invitation"),
        pending(),
        pending(),
        ready(()),
    )
    .await
    .unwrap();
    let report = verify(&fixture.0).unwrap();
    assert_eq!(report.entries, 2);
    assert!(report.unknown_outcome.is_empty());
    assert!(
        std::fs::read_to_string(&fixture.0)
            .unwrap()
            .contains("local_emergency")
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the local Wrangler relay"]
async fn the_emergency_signal_closes_an_active_host_and_audits_the_reason() {
    let fixture = Fixture::new();
    let log = ActionLog::open(&fixture.0).unwrap();
    let relay =
        std::env::var("AGENTDESK_E2E_RELAY").expect("run tests/e2e.ps1 to start a local relay");
    let host_relay = RelayEndpoint::local(&relay).unwrap();
    let (publish, code) = oneshot::channel();
    let (stop, emergency) = oneshot::channel();
    let host = tokio::spawn(async move {
        host::session::serve_controlled(
            &host_relay,
            log,
            None,
            |code| {
                publish
                    .send(code.to_owned())
                    .map_err(|_| std::io::Error::other("fixture closed"))
            },
            ready(Ok(true)),
            pending(),
            async {
                let _ = emergency.await;
            },
        )
        .await
    });
    timeout(Duration::from_secs(20), async {
        let invite = Invitation::parse(&code.await.unwrap()).unwrap();
        let mut socket = RelaySocket::client(&relay, &invite).await.unwrap();
        socket.wait_for_peer().await.unwrap();
        let mut channel = socket.authenticate(&invite, true).await.unwrap();
        assert_eq!(channel.receive().await.unwrap(), Packet::Accepted);
        stop.send(()).unwrap();
        assert!(channel.receive().await.is_err());
        host.await.unwrap().unwrap();
    })
    .await
    .unwrap();
    let report = verify(&fixture.0).unwrap();
    assert_eq!(report.entries, 4);
    assert!(report.unknown_outcome.is_empty());
    assert!(
        std::fs::read_to_string(&fixture.0)
            .unwrap()
            .contains("local_emergency")
    );
}
