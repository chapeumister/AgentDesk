#![cfg(windows)]

use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agentdesk_session::{
    DirectAddress, Invitation, Packet, RelayEndpoint, RelaySocket, SessionEndpoint,
};
use chainlog::{ActionLog, verify};
use proto::{ErrorCode, Frame};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines},
    net::TcpStream,
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::oneshot,
    time::timeout,
};
use zeroize::Zeroizing;

const WAIT: Duration = Duration::from_secs(25);

struct Files {
    host: PathBuf,
    client: PathBuf,
}

impl Files {
    fn new() -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base =
            std::env::temp_dir().join(format!("agentdesk-e2e-{}-{stamp}", std::process::id()));
        Self {
            host: base.with_extension("host.jsonl"),
            client: base.with_extension("client.jsonl"),
        }
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.host);
        let _ = std::fs::remove_file(&self.client);
    }
}

struct Operator {
    code: oneshot::Receiver<Zeroizing<String>>,
    prompt: oneshot::Receiver<()>,
    decision: oneshot::Sender<bool>,
    revoke: oneshot::Sender<()>,
    host: tokio::task::JoinHandle<io::Result<()>>,
}

fn start_host(endpoint: SessionEndpoint, path: &Path) -> Operator {
    let log = ActionLog::open(path).unwrap();
    let (published, code) = oneshot::channel();
    let (started, prompt) = oneshot::channel();
    let (decision, operator_answers) = oneshot::channel();
    let (revoke, operator_revokes) = oneshot::channel();
    let host = tokio::spawn(async move {
        host::session::serve_endpoint(
            &endpoint,
            log,
            None,
            |code| {
                published
                    .send(Zeroizing::new(code.to_owned()))
                    .map_err(|_| io::Error::other("test closed"))
            },
            async {
                started
                    .send(())
                    .map_err(|_| io::Error::other("operator missing"))?;
                operator_answers.await.map_err(io::Error::other)
            },
            async {
                let _ = operator_revokes.await;
            },
            std::future::pending(),
        )
        .await
    });
    Operator {
        code,
        prompt,
        decision,
        revoke,
        host,
    }
}

struct Mcp {
    process: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    id: u32,
}

impl Mcp {
    fn start(option: &str, address: &str, log: &Path) -> Self {
        let mut process = Command::new(env!("CARGO_BIN_EXE_agentdesk-client"))
            .args(["--viewer", option, address, "--audit-log"])
            .arg(log)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let input = process.stdin.take().unwrap();
        let output = BufReader::new(process.stdout.take().unwrap()).lines();
        Self {
            process,
            input,
            output,
            id: 0,
        }
    }

    async fn send(&mut self, message: Value) {
        let mut bytes = serde_json::to_vec(&message).unwrap();
        bytes.push(b'\n');
        self.input.write_all(&bytes).await.unwrap();
        self.input.flush().await.unwrap();
    }

    async fn begin(&mut self, method: &str, params: Value) -> u32 {
        self.id += 1;
        self.send(json!({"jsonrpc":"2.0", "id":self.id, "method":method, "params":params}))
            .await;
        self.id
    }

    async fn response(&mut self, id: u32) -> Value {
        let line = timeout(WAIT, self.output.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["id"], id);
        assert!(response.get("error").is_none(), "{response}");
        response["result"].clone()
    }

    async fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.begin(method, params).await;
        self.response(id).await
    }

    async fn call(&mut self, tool: &str, arguments: Value) -> Value {
        self.request("tools/call", json!({"name":tool,"arguments":arguments}))
            .await
    }

    async fn viewer_link(&mut self) -> Zeroizing<String> {
        let mut stderr = BufReader::new(self.process.stderr.take().unwrap()).lines();
        timeout(WAIT, async {
            while let Some(line) = stderr.next_line().await.unwrap() {
                if line.starts_with("http://127.0.0.1:") {
                    return Zeroizing::new(line);
                }
            }
            panic!("the viewer did not print a loopback address")
        })
        .await
        .unwrap()
    }
}

async fn viewer_state(link: &str) -> Value {
    let (address, token) = link
        .strip_prefix("http://")
        .unwrap()
        .split_once("/#")
        .unwrap();
    assert!(address.starts_with("127.0.0.1:"));
    timeout(WAIT, async {
        let mut socket = TcpStream::connect(address).await.unwrap();
        let headers = Zeroizing::new(format!("GET /api/state HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"));
        socket.write_all(headers.as_bytes()).await.unwrap();
        let mut raw = String::new();
        socket.read_to_string(&mut raw).await.unwrap();
        assert!(raw.starts_with("HTTP/1.1 200 "));
        serde_json::from_str(raw.split_once("\r\n\r\n").unwrap().1).unwrap()
    }).await.unwrap()
}

fn relay_url() -> String {
    std::env::var("AGENTDESK_E2E_RELAY").expect("run tests/e2e.ps1 to start a local relay")
}

fn relay_endpoint(relay: &str) -> RelayEndpoint {
    if relay.starts_with("wss://") {
        RelayEndpoint::remote(relay).unwrap()
    } else {
        RelayEndpoint::local(relay).unwrap()
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a Wrangler or WSS pilot relay"]
async fn mcp_diagnostic_is_consented_encrypted_audited_and_revocable() {
    let relay = relay_url();
    let option = if relay.starts_with("wss://") {
        "--remote-relay"
    } else {
        "--relay"
    };
    verify_mcp_diagnostic(
        SessionEndpoint::Relay(relay_endpoint(&relay)),
        option,
        &relay,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_diagnostic_connects_directly_with_consent_and_revocation() {
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = probe.local_addr().unwrap().to_string();
    drop(probe);
    let endpoint = SessionEndpoint::Direct(DirectAddress::parse(&address).unwrap());
    verify_mcp_diagnostic(endpoint, "--direct", &address).await;
}

async fn verify_mcp_diagnostic(endpoint: SessionEndpoint, option: &str, address: &str) {
    let files = Files::new();
    let Operator {
        code,
        prompt,
        decision,
        revoke,
        host,
    } = start_host(endpoint, &files.host);
    let invite = timeout(WAIT, code).await.unwrap().unwrap();
    let mut client = Mcp::start(option, address, &files.client);
    let viewer_link = client.viewer_link().await;

    let setup = client
        .request(
            "initialize",
            json!({
                "protocolVersion":"2025-11-25","capabilities":{},
                "clientInfo":{"name":"agentdesk-e2e","version":"0.1.0"},
            }),
        )
        .await;
    assert!(setup["protocolVersion"].is_string(), "{setup}");
    client
        .send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
        .await;
    let tools = client.request("tools/list", json!({})).await;
    let mut names: Vec<_> = tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["connect", "disconnect", "list_machines", "probe"]);

    let connection = client
        .begin(
            "tools/call",
            json!({
                "name":"connect","arguments":{"invitation":invite.as_str(),"label":"local-test"},
            }),
        )
        .await;
    timeout(WAIT, prompt).await.unwrap().unwrap();
    assert!(
        timeout(Duration::from_millis(150), client.output.next_line())
            .await
            .is_err()
    );
    decision.send(true).unwrap();
    let connected = client.response(connection).await;
    assert_eq!(connected["structuredContent"]["machine"], "local-test");

    let response = client.call("probe", json!({"machine":"local-test"})).await;
    let payload = &response["structuredContent"];
    assert_eq!(payload["untrusted_remote_content"], true);
    assert_eq!(payload["result"]["ok"], true);
    assert!(
        payload["result"]["content"]["card"]
            .as_str()
            .unwrap()
            .starts_with("shell:")
    );
    let unapproved_window = client
        .call(
            "probe",
            json!({"machine":"local-test", "detail":"window_tree"}),
        )
        .await;
    assert_eq!(unapproved_window["isError"], true);
    assert_eq!(
        unapproved_window["structuredContent"]["result"]["error"]["code"],
        "denied"
    );
    let unapproved_preview = client
        .call(
            "probe",
            json!({"machine":"local-test", "detail":"window_preview"}),
        )
        .await;
    assert_eq!(unapproved_preview["isError"], true);
    assert_eq!(
        unapproved_preview["structuredContent"]["result"]["error"]["code"],
        "denied"
    );
    let view = viewer_state(&viewer_link).await;
    assert_eq!(view["machines"][0]["machine"], "local-test");
    assert!(view["events"].as_array().unwrap().iter().any(|entry| {
        entry["card"]
            .as_str()
            .is_some_and(|card| card.starts_with("shell:"))
    }));
    assert!(!view.to_string().contains(invite.as_str()));

    revoke.send(()).unwrap();
    timeout(WAIT, host).await.unwrap().unwrap().unwrap();
    let response = client.call("probe", json!({"machine":"local-test"})).await;
    assert_eq!(response["isError"], true);
    let _ = client.process.kill().await;
    assert_eq!(verify(&files.host).unwrap().entries, 10);
    assert!(verify(&files.host).unwrap().unknown_outcome.is_empty());
    assert!(verify(&files.client).unwrap().unknown_outcome.is_empty());
    assert!(
        !std::fs::read_to_string(&files.client)
            .unwrap()
            .contains(invite.as_str())
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a Wrangler or WSS pilot relay"]
async fn host_enforces_operator_refusal_and_a_closed_tool_scope() {
    let relay = relay_url();
    for accepted in [false, true] {
        let files = Files::new();
        let Operator {
            code,
            prompt,
            decision,
            revoke,
            host,
        } = start_host(SessionEndpoint::Relay(relay_endpoint(&relay)), &files.host);
        let code = timeout(WAIT, code).await.unwrap().unwrap();
        let invite = Invitation::parse(&code).unwrap();
        let mut socket = RelaySocket::client_at(&relay_endpoint(&relay), &invite)
            .await
            .unwrap();
        timeout(WAIT, socket.wait_for_peer())
            .await
            .unwrap()
            .unwrap();
        let mut channel = socket.authenticate(&invite, true).await.unwrap();
        timeout(WAIT, prompt).await.unwrap().unwrap();
        decision.send(accepted).unwrap();
        let approval = timeout(WAIT, channel.receive()).await.unwrap().unwrap();
        if accepted {
            assert_eq!(approval, Packet::Accepted);
            channel
                .send(&Packet::Tool {
                    frame: Frame::Request {
                        id: 1,
                        tool: "out_of_scope_fixture".into(),
                        args: json!({"ignored":"fixture-secret"}),
                    },
                })
                .await
                .unwrap();
            let response = timeout(WAIT, channel.receive()).await.unwrap().unwrap();
            let Packet::Tool {
                frame: Frame::Response { id: 1, result },
            } = response
            else {
                panic!("unexpected response")
            };
            assert_eq!(result.error.unwrap().code, ErrorCode::Denied);
            revoke.send(()).unwrap();
        } else {
            assert_eq!(approval, Packet::Denied);
            assert!(timeout(WAIT, channel.receive()).await.unwrap().is_err());
        }
        timeout(WAIT, host).await.unwrap().unwrap().unwrap();
        assert_eq!(
            verify(&files.host).unwrap().entries,
            if accepted { 6 } else { 2 }
        );
        assert!(
            !std::fs::read_to_string(&files.host)
                .unwrap()
                .contains("fixture-secret")
        );
    }
}
