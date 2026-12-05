#![forbid(unsafe_code)]

mod machines;
mod service;
mod viewer;

use std::ffi::OsString;
use std::io::{self, ErrorKind};
use std::path::PathBuf;
use std::process::ExitCode;

use agentdesk_session::{DEFAULT_RELAY, DirectAddress, RelayEndpoint, SessionEndpoint};
use rmcp::{ServiceExt, transport::stdio};

use service::AgentDesk;

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("agentdesk-client: {error}");
            ExitCode::from(2)
        }
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let config = Config::parse(std::env::args_os().skip(1))?;
    let audit_path = match config.audit_path {
        Some(path) => path,
        None => default_log()?,
    };
    let mut service = AgentDesk::new(config.endpoint, chainlog::ActionLog::open(&audit_path)?);
    let viewer = if config.viewer {
        let feed = viewer::Feed::default();
        let server = viewer::start(service.machines(), feed.clone()).await?;
        service = service.with_viewer(feed);
        eprintln!("Visualizador do AgentDesk\n{}", server.url);
        Some(server)
    } else {
        None
    };
    service.serve(stdio()).await?.waiting().await?;
    drop(viewer);
    Ok(())
}

struct Config {
    endpoint: SessionEndpoint,
    audit_path: Option<PathBuf>,
    viewer: bool,
}

impl Config {
    fn parse(args: impl Iterator<Item = OsString>) -> io::Result<Self> {
        let mut args = args;
        let mut endpoint = None;
        let mut audit_path = None;
        let mut viewer = false;
        let usage = || {
            io::Error::new(
                ErrorKind::InvalidInput,
                "usage: agentdesk-client [--relay <local-url> | --remote-relay <wss-url> | --direct <ip:port>] [--audit-log <path>] [--viewer]",
            )
        };
        while let Some(argument) = args.next() {
            if argument == "--viewer" {
                if viewer {
                    return Err(usage());
                }
                viewer = true;
                continue;
            }
            let value = args.next().ok_or_else(usage)?;
            match argument.to_str() {
                Some("--relay") if endpoint.is_none() => {
                    endpoint = Some(SessionEndpoint::Relay(RelayEndpoint::local(
                        value.to_str().ok_or_else(usage)?,
                    )?))
                }
                Some("--remote-relay") if endpoint.is_none() => {
                    endpoint = Some(SessionEndpoint::Relay(RelayEndpoint::remote(
                        value.to_str().ok_or_else(usage)?,
                    )?))
                }
                Some("--direct") if endpoint.is_none() => {
                    endpoint = Some(SessionEndpoint::Direct(DirectAddress::parse(
                        value.to_str().ok_or_else(usage)?,
                    )?))
                }
                Some("--audit-log") if audit_path.is_none() => {
                    audit_path = Some(PathBuf::from(value))
                }
                _ => return Err(usage()),
            }
        }
        Ok(Self {
            endpoint: match endpoint {
                Some(endpoint) => endpoint,
                None => SessionEndpoint::Relay(RelayEndpoint::local(DEFAULT_RELAY)?),
            },
            audit_path,
            viewer,
        })
    }
}

fn default_log() -> io::Result<PathBuf> {
    let app_data = std::env::var_os("LOCALAPPDATA").ok_or_else(|| {
        io::Error::new(
            ErrorKind::NotFound,
            "LOCALAPPDATA is missing; set --audit-log",
        )
    })?;
    let log_dir = PathBuf::from(app_data)
        .join("AgentDesk")
        .join("client-logs");
    std::fs::create_dir_all(&log_dir)?;
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    Ok(log_dir.join(format!("{time}-{}.jsonl", std::process::id())))
}
