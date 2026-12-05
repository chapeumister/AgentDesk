use std::fmt;

use win::sysinfo::{Desktop, Directory, Session, Transport};

use super::{Facts, LanguageMode};

const MAX_CARD_BYTES: usize = 1600;

#[derive(Clone, Copy)]
pub enum Verdict {
    Ok,
    Warn,
    No,
    Unknown,
}

impl fmt::Display for Verdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Ok => "ok",
            Self::Warn => "warn",
            Self::No => "no",
            Self::Unknown => "unknown",
        })
    }
}

fn shell(facts: &Facts) -> Verdict {
    use LanguageMode::{Constrained, Full, NoLanguage, Restricted, Unavailable};
    match (facts.cmd_ok, facts.powershell_mode) {
        (Some(true), Some(Full)) => Verdict::Ok,
        (Some(false), Some(Unavailable)) => Verdict::No,
        (_, Some(Constrained | Restricted | NoLanguage))
        | (Some(false), _)
        | (Some(true), Some(Unavailable))
        | (None, Some(Full)) => Verdict::Warn,
        _ => Verdict::Unknown,
    }
}

pub fn render(facts: &Facts) -> String {
    let mut card = format!(
        "shell:{} uia:unknown capture:unknown ocr:unknown input:unknown\n",
        shell(facts)
    );
    let mut line = |text: String| {
        if card.len() + text.len() < MAX_CARD_BYTES {
            card.push_str(&text);
            card.push('\n');
        }
    };
    line(format!("agentdesk {} portable", env!("CARGO_PKG_VERSION")));
    if let Some(version) = &facts.windows {
        let family = match (version.workstation, version.build) {
            (Some(false), _) => "Windows Server",
            (Some(true), 22000..) => "Windows 11",
            (Some(true), _) => "Windows 10",
            (None, _) => "Windows",
        };
        let revision = version
            .revision
            .map_or_else(String::new, |ubr| format!(".{ubr}"));
        let edition = version
            .edition
            .as_deref()
            .map(safe_label)
            .unwrap_or_default();
        let release = version
            .release
            .as_deref()
            .map(safe_label)
            .unwrap_or_default();
        line(format!(
            "{family} {edition} {release} {}.{}.{}{revision}",
            version.major, version.minor, version.build
        ));
    }
    if facts.transport == Some(Transport::Rdp) {
        line("session_transport: rdp".into());
    }
    match facts.session {
        Some(Session::Locked) => line("session: locked".into()),
        Some(Session::Disconnected) => line("session: disconnected".into()),
        Some(Session::Other) => line("session: inactive".into()),
        None => line("session: unknown".into()),
        Some(Session::Active) => {}
    }
    match facts.input_desktop {
        Some(Desktop::Secure) => line("input_desktop: secure".into()),
        Some(Desktop::Other) => line("input_desktop: other".into()),
        None => line("input_desktop: unknown".into()),
        Some(Desktop::Default) => {}
    }
    if let Some(keyboard) = &facts.keyboard {
        let ime = if keyboard.ime { " ime" } else { "" };
        line(format!("keyboard: 0x{:04x}{ime}", keyboard.language_id));
    }
    if let Some(language) = facts.ui_language {
        if facts
            .keyboard
            .as_ref()
            .is_none_or(|keyboard| keyboard.language_id != language)
        {
            line(format!("ui_language: 0x{language:04x}"));
        }
    }
    if facts.decimal_separator == Some(',') {
        line("decimal_separator: comma".into());
    }
    if let (Some(monitors), Some(rect)) = (&facts.monitors, &facts.virtual_screen) {
        line(format!(
            "monitors: {}; desktop: ({},{})-({},{})",
            monitors.len(),
            rect.left,
            rect.top,
            rect.right,
            rect.bottom
        ));
        for (index, monitor) in monitors.iter().take(4).enumerate() {
            let rect = monitor.rect;
            let dpi = monitor
                .dpi
                .map_or_else(|| "unknown".into(), |dpi| dpi.to_string());
            let primary = if monitor.primary { " primary" } else { "" };
            line(format!(
                "  {}: ({},{})-({},{}) dpi={dpi}{primary}",
                index + 1,
                rect.left,
                rect.top,
                rect.right,
                rect.bottom
            ));
        }
    } else {
        line("monitors: unknown".into());
    }
    if facts.cmd_ok == Some(false) {
        line("cmd: failed".into());
    }
    match facts.powershell_mode {
        Some(LanguageMode::Constrained) => line("powershell: constrained language".into()),
        Some(LanguageMode::Restricted) => line("powershell: restricted language".into()),
        Some(LanguageMode::NoLanguage) => line("powershell: no language".into()),
        Some(LanguageMode::Unavailable) => line("powershell: unavailable".into()),
        None => line("powershell: unknown".into()),
        Some(LanguageMode::Full) => {}
    }
    if let Some(privilege) = &facts.privilege {
        if privilege.elevated == Some(true) {
            line("process: elevated".into());
        } else if privilege.filtered_token == Some(true) {
            line("process: filtered token".into());
        }
        if privilege.uac_enabled == Some(false) {
            line("uac: disabled".into());
        } else if privilege.secure_prompt == Some(false) {
            line("uac: consent prompt uses interactive desktop".into());
        }
    }
    if let Some(management) = &facts.management {
        match management.directory {
            Some(Directory::ActiveDirectory) => line("device_management: Active Directory".into()),
            Some(Directory::Entra) => line("device_management: Microsoft Entra".into()),
            Some(Directory::Hybrid) => line("device_management: hybrid join".into()),
            Some(Directory::Workgroup) | None => {}
        }
        if management.mdm_registered == Some(true) {
            line("device_management: MDM registered".into());
        }
    }
    if let Some(power) = &facts.power {
        if power.on_ac == Some(false) {
            let battery = power
                .battery_percent
                .map_or_else(|| "unknown".into(), |percent| format!("{percent}%"));
            line(format!("power: battery {battery}"));
        }
        if power.battery_saver {
            line("battery_saver: on".into());
        }
    }
    if let Some(clock) = facts.clock {
        if clock.skew_ms.unsigned_abs() >= 2_000 {
            line(format!(
                "clock: skew {} ms, rtt {} ms",
                clock.skew_ms, clock.rtt_ms
            ));
        }
    }
    card
}

fn safe_label(value: &str) -> String {
    value
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(32)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_card_has_verdicts_and_stays_within_budget() {
        let card = render(&Facts {
            cmd_ok: Some(true),
            powershell_mode: Some(LanguageMode::Full),
            ..Facts::default()
        });
        assert!(
            card.starts_with("shell:ok uia:unknown capture:unknown ocr:unknown input:unknown\n")
        );
        assert!(!card.contains("session: active"));
        assert!(card.len() <= MAX_CARD_BYTES);
    }

    #[test]
    fn card_reports_limited_shell_and_omits_multiline_metadata() {
        let facts = Facts {
            cmd_ok: Some(true),
            powershell_mode: Some(LanguageMode::Constrained),
            windows: Some(win::sysinfo::WindowsVersion {
                major: 10,
                minor: 0,
                build: 26200,
                revision: Some(1),
                edition: Some("Pro\ninput: ok".into()),
                release: Some("25H2".into()),
                workstation: Some(true),
            }),
            session: Some(Session::Locked),
            ..Facts::default()
        };
        let card = render(&facts);
        assert!(card.starts_with("shell:warn"));
        assert!(card.contains("Windows 11"));
        assert!(card.contains("session: locked"));
        assert!(!card.contains("\ninput: ok"));
    }
}
