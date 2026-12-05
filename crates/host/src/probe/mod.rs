//! Bounded, read-only capability checks for the local Windows host.

mod card;
mod live;

use std::time::Duration;

use win::sysinfo::{
    self, Desktop, Keyboard, Management, Monitor, Power, Privilege, Rect, Session, Transport,
    WindowsVersion,
};

pub use card::{Verdict, render};
pub use live::{LanguageMode, live};

#[derive(Clone, Copy)]
pub struct ClockSkew {
    pub skew_ms: i64,
    pub rtt_ms: u32,
}

#[derive(Default)]
pub struct Facts {
    pub windows: Option<WindowsVersion>,
    pub session: Option<Session>,
    pub transport: Option<Transport>,
    pub input_desktop: Option<Desktop>,
    pub idle_seconds: Option<u32>,
    pub keyboard: Option<Keyboard>,
    pub ui_language: Option<u16>,
    pub decimal_separator: Option<char>,
    pub monitors: Option<Vec<Monitor>>,
    pub virtual_screen: Option<Rect>,
    pub privilege: Option<Privilege>,
    pub management: Option<Management>,
    pub power: Option<Power>,
    pub clock: Option<ClockSkew>,
    pub cmd_ok: Option<bool>,
    pub powershell_mode: Option<LanguageMode>,
}

pub fn fast() -> Facts {
    let monitors = sysinfo::monitors();
    let virtual_screen = monitors.as_deref().and_then(|monitors| {
        monitors
            .iter()
            .map(|monitor| monitor.rect)
            .reduce(|a, b| Rect {
                left: a.left.min(b.left),
                top: a.top.min(b.top),
                right: a.right.max(b.right),
                bottom: a.bottom.max(b.bottom),
            })
    });
    Facts {
        windows: sysinfo::windows_version(),
        idle_seconds: sysinfo::idle_seconds(),
        keyboard: sysinfo::keyboard(),
        ui_language: Some(sysinfo::ui_language()),
        decimal_separator: sysinfo::decimal_separator(),
        monitors,
        virtual_screen,
        privilege: Some(sysinfo::privilege()),
        power: sysinfo::power(),
        ..Facts::default()
    }
}

pub fn collect(clock: Option<ClockSkew>) -> Facts {
    let mut facts = fast();
    facts.clock = clock;
    live(&mut facts, Duration::from_secs(2));
    facts
}
