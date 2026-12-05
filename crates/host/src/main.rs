#![forbid(unsafe_code)]

use std::process::ExitCode;

#[cfg(windows)]
use agentdesk_session::{DirectAddress, RelayEndpoint, SessionEndpoint};
#[cfg(windows)]
use std::{
    io::{self, IsTerminal, Write},
    path::Path,
    sync::Arc,
};

#[cfg(windows)]
fn main() -> ExitCode {
    const USAGE: &str = "Usage: agentdesk-host --probe [--audit-log <path>]\n       agentdesk-host --verify-log <path>\n       agentdesk-host --serve-local [relay-url] --audit-log <path>\n       agentdesk-host --serve-remote <wss-url> --audit-log <path>\n       agentdesk-host --serve-direct <ip:port> --audit-log <path>\n       agentdesk-host --windows\n       agentdesk-host --serve-window-local --window <id> --audit-log <path>\n       agentdesk-host --serve-window-preview-local --window <id> --audit-log <path>\n       agentdesk-host --panic";
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let result = match args.as_slice() {
        [option] if option == "--help" || option == "-h" => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        [option] if option == "--probe" => probe(None),
        [option] if option == "--windows" => list_windows(),
        [option] if option == "--panic" => panic_stop(),
        [option, flag, path] if option == "--probe" && flag == "--audit-log" => {
            probe(Some(Path::new(path)))
        }
        [option, path] if option == "--verify-log" => verify(Path::new(path)),
        [option, flag, path] if option == "--serve-local" && flag == "--audit-log" => {
            serve_local(agentdesk_session::DEFAULT_RELAY, Path::new(path))
        }
        [option, relay, flag, path] if option == "--serve-local" && flag == "--audit-log" => {
            match relay.to_str() {
                Some(relay) => serve_local(relay, Path::new(path)),
                None => Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "relay_not_local",
                )),
            }
        }
        [option, relay, flag, path] if option == "--serve-remote" && flag == "--audit-log" => {
            match relay.to_str() {
                Some(relay) => RelayEndpoint::remote(relay).and_then(|relay| {
                    serve_session(&SessionEndpoint::Relay(relay), Path::new(path), None)
                }),
                None => Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "remote relay must be a wss origin",
                )),
            }
        }
        [option, address, flag, path] if option == "--serve-direct" && flag == "--audit-log" => {
            DirectAddress::parse(&address.to_string_lossy()).and_then(|address| {
                serve_session(&SessionEndpoint::Direct(address), Path::new(path), None)
            })
        }
        [option, window_flag, id, audit_flag, path]
            if (option == "--serve-window-local" || option == "--serve-window-preview-local")
                && window_flag == "--window"
                && audit_flag == "--audit-log" =>
        {
            serve_selected_window(
                id,
                Path::new(path),
                option == "--serve-window-preview-local",
            )
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("agentdesk-host: {error}");
            if error.kind() == io::ErrorKind::InvalidInput {
                ExitCode::from(2)
            } else {
                ExitCode::FAILURE
            }
        }
    }
}

#[cfg(windows)]
fn serve_local(relay: &str, log_path: &Path) -> io::Result<()> {
    let relay = RelayEndpoint::local(relay)?;
    serve_session(&SessionEndpoint::Relay(relay), log_path, None)
}

#[cfg(windows)]
fn list_windows() -> io::Result<()> {
    for window in win::view::list()? {
        println!(
            "0x{:x}  {}  {}",
            window.id() as usize,
            window.app(),
            window.title()
        );
    }
    Ok(())
}

#[cfg(windows)]
fn serve_selected_window(id: &std::ffi::OsStr, log_path: &Path, preview: bool) -> io::Result<()> {
    let window = id
        .to_str()
        .and_then(|id| id.strip_prefix("0x"))
        .and_then(|hex| usize::from_str_radix(hex, 16).ok())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "use o identificador hexadecimal exibido por --windows",
            )
        })?;
    let relay = RelayEndpoint::local(agentdesk_session::DEFAULT_RELAY)?;
    serve_session(
        &SessionEndpoint::Relay(relay),
        log_path,
        Some((window as isize, preview)),
    )
}

#[cfg(windows)]
fn serve_session(
    endpoint: &SessionEndpoint,
    log_path: &Path,
    window: Option<(isize, bool)>,
) -> io::Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "abra o host em um terminal interativo para aceitar a sessão",
        ));
    }
    let selected_window = window
        .map(|(id, preview)| {
            win::view::SelectedWindow::open(id)
                .map(|window| host::session::WindowShare { window, preview })
        })
        .transpose()?;
    let prompt = match &selected_window {
        Some(share) => {
            let scope = if share.preview { "ao diagnóstico, à estrutura e à prévia visual" } else { "ao diagnóstico e à estrutura" };
            format!(
                "Um cliente autenticado pediu acesso {scope} da janela {} · {}. Digite ACEITAR em até 60 segundos. Mantenha a janela escolhida em primeiro plano.",
                share.window.app(), share.window.title()
            )
        }
        None => "Um cliente autenticado pediu acesso ao diagnóstico de leitura. Digite ACEITAR em até 60 segundos.".to_owned(),
    };
    let stop = Arc::new(win::stop_event::StopEvent::register()?);
    let log = chainlog::ActionLog::open(log_path)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let (notifier, notified) = tokio::sync::oneshot::channel();
    let watcher_event = Arc::clone(&stop);
    let watcher = std::thread::Builder::new().spawn(move || {
        let _ = watcher_event.wait();
        let _ = notifier.send(());
    })?;
    let result = runtime.block_on(host::session::serve_endpoint(
        endpoint,
        log,
        selected_window,
        |code| {
            let mut output = io::stdout().lock();
            writeln!(output, "Convite temporário do AgentDesk: {code}")?;
            output.flush()
        },
        async {
            let decision = console_line(&prompt).await?;
            Ok(decision.trim() == "ACEITAR")
        },
        async {
            let _ =
                console_line("Sessão de diagnóstico ativa. Pressione Enter para encerrar.").await;
        },
        async {
            let _ = notified.await;
        },
    ));
    let signaled = stop.signal();
    if signaled.is_ok() {
        let _ = watcher.join();
    }
    result?;
    signaled?;
    println!("Sessão do AgentDesk encerrada.");
    Ok(())
}

#[cfg(windows)]
fn panic_stop() -> io::Result<()> {
    if win::stop_event::request_stop()? {
        println!("Encerramento solicitado ao AgentDesk.");
    } else {
        println!("Nenhuma sessão do AgentDesk registrada neste desktop.");
    }
    Ok(())
}

#[cfg(windows)]
async fn console_line(message: &str) -> io::Result<String> {
    let mut output = io::stdout().lock();
    writeln!(output, "{message}")?;
    output.flush()?;
    drop(output);
    let (sender, receiver) = tokio::sync::oneshot::channel();
    std::thread::Builder::new().spawn(move || {
        let mut input = String::new();
        let result = io::stdin().read_line(&mut input).map(|_| input);
        let _ = sender.send(result);
    })?;
    receiver.await.map_err(io::Error::other)?
}

#[cfg(windows)]
fn probe(log_path: Option<&Path>) -> io::Result<()> {
    let mut audit = match log_path {
        Some(path) => {
            let mut log = chainlog::ActionLog::open(path)?;
            let seq = log.intent(0, "probe", &serde_json::json!({}))?;
            Some((log, seq))
        }
        None => None,
    };
    let card = host::probe::render(&host::probe::collect(None));
    if let Some((log, seq)) = &mut audit {
        log.result(*seq, chainlog::digest(card.as_bytes()))?;
    }
    print!("{card}");
    Ok(())
}

#[cfg(windows)]
fn verify(path: &Path) -> io::Result<()> {
    let report = chainlog::verify(path).map_err(io::Error::other)?;
    let head: String = report
        .head
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    println!(
        "{}",
        serde_json::json!({
            "entries": report.entries,
            "head": head,
            "unknown_outcome": report.unknown_outcome,
        })
    );
    Ok(())
}

#[cfg(not(windows))]
fn main() -> ExitCode {
    eprintln!("AgentDesk host requires Windows");
    ExitCode::from(2)
}
