use std::ffi::OsStr;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use win::{
    job::{RunOutput, SessionJob},
    sysinfo::{self, Desktop, Management, Session, Transport},
};

use super::Facts;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LanguageMode {
    Full,
    Constrained,
    Restricted,
    NoLanguage,
    Unavailable,
}

enum Observation {
    Cmd(Option<bool>),
    PowerShell(Option<LanguageMode>),
    Management(Management),
    Desktop(Option<Session>, Option<Transport>, Option<Desktop>),
    Dpi(Vec<Option<u32>>),
}

pub fn live(facts: &mut Facts, budget: Duration) {
    facts.cmd_ok = None;
    facts.powershell_mode = None;
    facts.management = None;
    facts.session = None;
    facts.transport = None;
    facts.input_desktop = None;
    if let Some(monitors) = &mut facts.monitors {
        for monitor in monitors {
            monitor.dpi = None;
        }
    }
    let budget = budget.min(Duration::from_secs(2));
    if budget.is_zero() {
        return;
    }
    let stop = Instant::now() + budget;
    let Some(system) = sysinfo::system_directory() else {
        return;
    };
    let (tx, rx) = mpsc::channel();
    let cmd_tx = tx.clone();
    let powershell_tx = tx.clone();
    let management_tx = tx.clone();
    let desktop_tx = tx.clone();
    let cmd = system.join("cmd.exe");
    let powershell = system.join(r"WindowsPowerShell\v1.0\powershell.exe");

    let _ = std::thread::Builder::new().spawn(move || {
        let args = ["/d", "/c", "exit 0"];
        let result = run(cmd, &args, stop).map(|output| output.exit_code == Some(0));
        let _ = cmd_tx.send(Observation::Cmd(result));
    });
    let _ = std::thread::Builder::new().spawn(move || {
        let args = [
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "$ExecutionContext.SessionState.LanguageMode",
        ];
        let result = run(powershell, &args, stop).map(|output| {
            match (output.exit_code, output.stdout.trim_ascii()) {
                (Some(0), b"FullLanguage") => LanguageMode::Full,
                (Some(0), b"ConstrainedLanguage") => LanguageMode::Constrained,
                (Some(0), b"RestrictedLanguage") => LanguageMode::Restricted,
                (Some(0), b"NoLanguage") => LanguageMode::NoLanguage,
                _ => LanguageMode::Unavailable,
            }
        });
        let _ = powershell_tx.send(Observation::PowerShell(result));
    });
    let _ = std::thread::Builder::new().spawn(move || {
        let _ = management_tx.send(Observation::Management(sysinfo::management()));
    });
    let _ = std::thread::Builder::new().spawn(move || {
        let _ = desktop_tx.send(Observation::Desktop(
            sysinfo::session(),
            sysinfo::transport(),
            sysinfo::input_desktop(),
        ));
    });

    if let Some(monitors) = &facts.monitors {
        let rects: Vec<_> = monitors.iter().map(|monitor| monitor.rect).collect();
        let _ = std::thread::Builder::new().spawn(move || {
            let dpi = rects.into_iter().map(sysinfo::monitor_dpi).collect();
            let _ = tx.send(Observation::Dpi(dpi));
        });
    } else {
        drop(tx);
    }

    while let Ok(observation) = rx.recv_timeout(stop.saturating_duration_since(Instant::now())) {
        match observation {
            Observation::Cmd(value) => facts.cmd_ok = value,
            Observation::PowerShell(value) => facts.powershell_mode = value,
            Observation::Management(value) => facts.management = Some(value),
            Observation::Desktop(session, transport, desktop) => {
                facts.session = session;
                facts.transport = transport;
                facts.input_desktop = desktop;
            }
            Observation::Dpi(dpi) => {
                if let Some(monitors) = &mut facts.monitors {
                    for (monitor, dpi) in monitors.iter_mut().zip(dpi) {
                        monitor.dpi = dpi;
                    }
                }
            }
        }
    }
}

fn run(path: PathBuf, args: &[&str], stop: Instant) -> Option<RunOutput> {
    let remaining = stop.checked_duration_since(Instant::now())?;
    let job = SessionJob::new().ok()?;
    let args: Vec<_> = args.iter().map(OsStr::new).collect();
    let output = job
        .run(path.as_os_str(), &args, path.parent(), remaining, 1024)
        .ok()?;
    (!output.timed_out && output.read_error.is_none()).then_some(output)
}
