use std::io;
use std::net::{Ipv4Addr, UdpSocket};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agentdesk_session::{DirectAddress, RelayEndpoint, SessionEndpoint};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chainlog::ActionLog;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use tokio::{net::TcpListener, sync::oneshot};

const DIRECT_PORT: u16 = 8788;
const PANEL_IDLE: Duration = Duration::from_secs(45);

struct Config {
    relay: Option<(String, RelayEndpoint)>,
    local_ip: Option<Ipv4Addr>,
    logs: PathBuf,
    open_browser: bool,
}

impl Config {
    fn read() -> io::Result<Self> {
        let mut relay = None;
        let mut local_ip = None;
        let mut open_browser = true;
        let mut arguments = std::env::args().skip(1);
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid AgentDesk startup option",
            )
        };
        while let Some(argument) = arguments.next() {
            match argument.as_str() {
                "--relay" if relay.is_none() => relay = Some(arguments.next().ok_or_else(invalid)?),
                "--local-ip" if local_ip.is_none() => {
                    local_ip = Some(
                        arguments
                            .next()
                            .ok_or_else(invalid)?
                            .parse()
                            .map_err(|_| invalid())?,
                    );
                }
                "--no-browser" if open_browser => open_browser = false,
                _ => return Err(invalid()),
            }
        }
        if relay.is_none() {
            let config = std::env::current_exe()?.with_file_name("agentdesk-relay.txt");
            relay = match std::fs::read_to_string(config) {
                Ok(value) if !value.trim().is_empty() => Some(value.trim().to_owned()),
                Ok(_) => None,
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(error),
            };
            relay = relay.or_else(|| option_env!("AGENTDESK_RELAY_URL").map(str::to_owned));
        }
        let relay = relay
            .map(|address| RelayEndpoint::remote(&address).map(|relay| (address, relay)))
            .transpose()?;
        let logs = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or_else(invalid)?)
            .join("AgentDesk")
            .join("support-logs");
        std::fs::create_dir_all(&logs)?;
        Ok(Self {
            relay,
            local_ip,
            logs,
            open_browser,
        })
    }

    fn endpoint(&self, mode: Mode) -> io::Result<(String, SessionEndpoint)> {
        match mode {
            Mode::Internet => self
                .relay
                .as_ref()
                .map(|(address, relay)| (address.clone(), SessionEndpoint::Relay(relay.clone())))
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::NotConnected, "internet relay unavailable")
                }),
            Mode::Local => {
                let ip = if let Some(ip) = self.local_ip {
                    ip
                } else {
                    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
                    // A UDP connect selects the local interface without sending a packet.
                    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9))?;
                    let std::net::SocketAddr::V4(address) = socket.local_addr()? else {
                        return Err(io::Error::other("IPv4 interface unavailable"));
                    };
                    *address.ip()
                };
                let address = format!("{ip}:{DIRECT_PORT}");
                let endpoint = SessionEndpoint::Direct(DirectAddress::parse(&address)?);
                Ok((address, endpoint))
            }
        }
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Local,
    Internet,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Idle,
    Starting,
    Waiting,
    Requested,
    Active,
    Ending,
    Finished,
    RelayUnavailable,
    InvitationExpired,
    Failed,
}

#[derive(Clone, Serialize)]
struct View {
    id: u64,
    phase: Phase,
    invite: Option<String>,
    endpoint: Option<String>,
    internet: bool,
}

struct Controls {
    decision: Option<oneshot::Sender<bool>>,
    revoke: Option<oneshot::Sender<()>>,
    cancel: Option<oneshot::Sender<()>>,
}

struct Panel {
    view: View,
    controls: Option<Controls>,
    last_seen: Instant,
}

struct App {
    config: Config,
    panel: Mutex<Panel>,
    authority: String,
    origin: String,
    auth: String,
}

impl App {
    fn panel(&self) -> std::sync::MutexGuard<'_, Panel> {
        self.panel.lock().unwrap_or_else(|error| error.into_inner())
    }
}

#[derive(Deserialize)]
struct Start {
    mode: Mode,
}

#[derive(Deserialize)]
struct Decision {
    id: u64,
    approve: bool,
}

#[derive(Deserialize)]
struct End {
    id: u64,
}

pub async fn run() -> io::Result<()> {
    let config = Config::read()?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let authority = listener.local_addr()?.to_string();
    let origin = format!("http://{authority}");
    let mut entropy = [0; 32];
    getrandom::fill(&mut entropy)
        .map_err(|_| io::Error::other("could not secure the local panel"))?;
    let token = URL_SAFE_NO_PAD.encode(entropy);
    let url = format!("{origin}/#{token}");
    let open_browser = config.open_browser;
    let panel = Panel {
        view: View {
            id: 0,
            phase: Phase::Idle,
            invite: None,
            endpoint: None,
            internet: config.relay.is_some(),
        },
        controls: None,
        last_seen: Instant::now(),
    };
    let app = Arc::new(App {
        config,
        panel: Mutex::new(panel),
        authority,
        origin,
        auth: format!("Bearer {token}"),
    });
    let router = Router::new()
        .route(
            "/",
            get(|| async {
                asset(
                    "text/html; charset=utf-8",
                    include_str!("desktop/index.html"),
                )
            }),
        )
        .route(
            "/app.js",
            get(|| async {
                asset(
                    "application/javascript; charset=utf-8",
                    include_str!("desktop/app.js"),
                )
            }),
        )
        .route(
            "/style.css",
            get(|| async { asset("text/css; charset=utf-8", include_str!("desktop/style.css")) }),
        )
        .route("/favicon.ico", get(|| async { StatusCode::NO_CONTENT }))
        .route("/api/state", get(state))
        .route("/api/start", post(start))
        .route("/api/decision", post(decide))
        .route("/api/end", post(end))
        .layer(DefaultBodyLimit::max(512))
        .layer(middleware::from_fn_with_state(app.clone(), local_request))
        .with_state(app.clone());

    if open_browser {
        let windows = std::env::var_os("SystemRoot")
            .ok_or_else(|| io::Error::other("Windows was not found"))?;
        std::process::Command::new(PathBuf::from(windows).join("explorer.exe"))
            .arg(&url)
            .spawn()?;
    } else {
        println!("{url}");
    }
    axum::serve(listener, router)
        .with_graceful_shutdown(pause_when_closed(app))
        .await
}

async fn local_request(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    fn matches_one(headers: &HeaderMap, header: header::HeaderName, expected: &[u8]) -> bool {
        let mut values = headers.get_all(header).iter();
        values
            .next()
            .is_some_and(|value| value.as_bytes().ct_eq(expected).into())
            && values.next().is_none()
    }
    let headers = request.headers();
    if !matches_one(headers, header::HOST, app.authority.as_bytes())
        || (headers.contains_key(header::ORIGIN)
            && !matches_one(headers, header::ORIGIN, app.origin.as_bytes()))
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    if request.uri().path().starts_with("/api/")
        && !matches_one(headers, header::AUTHORIZATION, app.auth.as_bytes())
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'"));
    response
}

fn asset(content_type: &'static str, content: &'static str) -> impl IntoResponse {
    ([(header::CONTENT_TYPE, content_type)], content)
}

async fn state(State(app): State<Arc<App>>) -> Json<View> {
    let mut panel = app.panel();
    panel.last_seen = Instant::now();
    Json(panel.view.clone())
}

async fn start(State(app): State<Arc<App>>, Json(request): Json<Start>) -> StatusCode {
    let mut panel = app.panel();
    if panel.controls.is_some() {
        return StatusCode::CONFLICT;
    }
    let Ok((address, endpoint)) = app.config.endpoint(request.mode) else {
        return StatusCode::SERVICE_UNAVAILABLE;
    };
    let (decision, decide) = oneshot::channel();
    let (revoke, revoked) = oneshot::channel();
    let (cancel, cancelled) = oneshot::channel();
    panel.view.id += 1;
    let id = panel.view.id;
    panel.view.phase = Phase::Starting;
    panel.view.invite = None;
    panel.view.endpoint = Some(address);
    panel.controls = Some(Controls {
        decision: Some(decision),
        revoke: Some(revoke),
        cancel: Some(cancel),
    });
    panel.last_seen = Instant::now();
    drop(panel);

    tokio::spawn(async move {
        let result = async {
            let mut random = [0; 12];
            getrandom::fill(&mut random)
                .map_err(|_| io::Error::other("audit filename unavailable"))?;
            let audit = ActionLog::open(
                &app.config
                    .logs
                    .join(format!("support-{}.jsonl", URL_SAFE_NO_PAD.encode(random))),
            )?;
            host::session::serve_endpoint(
                &endpoint,
                audit,
                None,
                |code| {
                    let mut panel = app.panel();
                    if panel.view.id == id && panel.view.phase == Phase::Starting {
                        panel.view.phase = Phase::Waiting;
                        panel.view.invite = Some(code.to_owned());
                    }
                    Ok(())
                },
                async {
                    {
                        let mut panel = app.panel();
                        if panel.view.id == id && panel.view.phase == Phase::Waiting {
                            panel.view.phase = Phase::Requested;
                            panel.view.invite = None;
                        }
                    }
                    Ok(decide.await.unwrap_or(false))
                },
                async {
                    let _ = revoked.await;
                },
                async {
                    let _ = cancelled.await;
                },
            )
            .await
        }
        .await;
        let mut panel = app.panel();
        if panel.view.id == id {
            panel.view.phase = match result {
                Ok(()) => Phase::Finished,
                Err(_)
                    if panel.view.phase == Phase::Starting
                        && matches!(request.mode, Mode::Internet) =>
                {
                    Phase::RelayUnavailable
                }
                Err(error)
                    if panel.view.phase == Phase::Waiting
                        && error.kind() == io::ErrorKind::TimedOut =>
                {
                    Phase::InvitationExpired
                }
                Err(_) => Phase::Failed,
            };
            panel.view.invite = None;
            panel.view.endpoint = None;
            panel.controls = None;
        }
    });
    StatusCode::NO_CONTENT
}

async fn decide(State(app): State<Arc<App>>, Json(action): Json<Decision>) -> StatusCode {
    let mut panel = app.panel();
    if panel.view.id != action.id || panel.view.phase != Phase::Requested {
        return StatusCode::CONFLICT;
    }
    let Some(sender) = panel
        .controls
        .as_mut()
        .and_then(|controls| controls.decision.take())
    else {
        return StatusCode::CONFLICT;
    };
    panel.view.phase = if action.approve {
        Phase::Active
    } else {
        Phase::Ending
    };
    let _ = sender.send(action.approve);
    StatusCode::NO_CONTENT
}

async fn end(State(app): State<Arc<App>>, Json(action): Json<End>) -> StatusCode {
    let mut panel = app.panel();
    if panel.view.id != action.id {
        return StatusCode::CONFLICT;
    }
    stop(&mut panel);
    StatusCode::NO_CONTENT
}

fn stop(panel: &mut Panel) {
    let Some(controls) = &mut panel.controls else {
        return;
    };
    let sender = if panel.view.phase == Phase::Active {
        controls.revoke.take()
    } else {
        controls.cancel.take()
    };
    panel.view.phase = Phase::Ending;
    panel.view.invite = None;
    if let Some(sender) = sender {
        let _ = sender.send(());
    }
}

async fn pause_when_closed(app: Arc<App>) {
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let mut panel = app.panel();
        if panel.last_seen.elapsed() >= PANEL_IDLE {
            stop(&mut panel);
            break;
        }
    }
    let _ = tokio::time::timeout(Duration::from_secs(7), async {
        while app.panel().controls.is_some() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
}
