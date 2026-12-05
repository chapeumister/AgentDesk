//! Read-only facts about the Windows session hosting AgentDesk.

use std::path::PathBuf;

use windows::Win32::Foundation::{ERROR_SUCCESS, HANDLE, HWND, LPARAM, RECT};
use windows::Win32::Globalization::{GetLocaleInfoEx, GetUserDefaultUILanguage, LOCALE_SDECIMAL};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
};
use windows::Win32::Management::MobileDeviceManagementRegistration::IsDeviceRegisteredWithManagement;
use windows::Win32::NetworkManagement::NetManagement::{
    DSREG_DEVICE_JOIN, NetApiBufferFree, NetFreeAadJoinInformation, NetGetAadJoinInformation,
    NetGetJoinInformation, NetSetupDomainName, NetSetupWorkgroupName,
};
use windows::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION_TYPE, TOKEN_QUERY, TokenElevation, TokenElevationType,
    TokenElevationTypeLimited,
};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY, RegGetValueW,
};
use windows::Win32::System::RemoteDesktop::{
    WTS_CURRENT_SESSION, WTS_INFO_CLASS, WTS_SESSIONSTATE_LOCK, WTS_SESSIONSTATE_UNLOCK, WTSActive,
    WTSClientProtocolType, WTSDisconnected, WTSFreeMemory, WTSINFOEXW, WTSQuerySessionInformationW,
    WTSSessionInfoEx,
};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, GetUserObjectInformationW,
    OpenInputDesktop, UOI_NAME,
};
use windows::Win32::System::SystemInformation::{GetSystemDirectoryW, GetTickCount};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::HiDpi::{
    AreDpiAwarenessContextsEqual, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
    GetWindowDpiAwarenessContext,
};
use windows::Win32::UI::Input::Ime::ImmIsIME;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayout, GetLastInputInfo, LASTINPUTINFO,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GetForegroundWindow, GetWindowThreadProcessId,
    MONITORINFOF_PRIMARY, WINDOW_EX_STYLE, WS_POPUP,
};
use windows::core::{BOOL, PCWSTR, PWSTR, w};

use crate::job::Owned;

const CURRENT_VERSION: PCWSTR = w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
const SYSTEM_POLICIES: PCWSTR = w!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System");

pub struct WindowsVersion {
    pub major: u32,
    pub minor: u32,
    pub build: u32,
    pub revision: Option<u32>,
    pub edition: Option<String>,
    pub release: Option<String>,
    pub workstation: Option<bool>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Session {
    Active,
    Locked,
    Disconnected,
    Other,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Transport {
    Console,
    Rdp,
    Other,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Desktop {
    Default,
    Secure,
    Other,
}

pub struct Keyboard {
    pub language_id: u16,
    pub ime: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl From<RECT> for Rect {
    fn from(rect: RECT) -> Self {
        Self {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        }
    }
}

pub struct Monitor {
    pub rect: Rect,
    pub dpi: Option<u32>,
    pub primary: bool,
}

pub struct Power {
    pub on_ac: Option<bool>,
    pub battery_percent: Option<u8>,
    pub battery_saver: bool,
}

#[derive(Clone, Copy)]
pub enum Directory {
    Workgroup,
    ActiveDirectory,
    Entra,
    Hybrid,
}

pub struct Management {
    pub directory: Option<Directory>,
    pub mdm_registered: Option<bool>,
}

pub struct Privilege {
    pub elevated: Option<bool>,
    pub filtered_token: Option<bool>,
    pub uac_enabled: Option<bool>,
    pub secure_prompt: Option<bool>,
}

fn dword(key: PCWSTR, name: PCWSTR) -> Option<u32> {
    let mut value = 0u32;
    let mut len = size_of::<u32>() as u32;
    // SAFETY: supplied names are static wide strings and the output is a u32.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key,
            name,
            RRF_RT_REG_DWORD | RRF_SUBKEY_WOW6464KEY,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut len),
        )
    };
    (status == ERROR_SUCCESS && len == size_of::<u32>() as u32).then_some(value)
}

fn string(key: PCWSTR, name: PCWSTR) -> Option<String> {
    let mut buffer = [0u16; 128];
    let mut len = size_of_val(&buffer) as u32;
    // SAFETY: supplied names are static wide strings and len is the output capacity in bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key,
            name,
            RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut len),
        )
    };
    (status == ERROR_SUCCESS).then(|| wide(&buffer))?
}

fn wide(buffer: &[u16]) -> Option<String> {
    let end = buffer
        .iter()
        .position(|&ch| ch == 0)
        .unwrap_or(buffer.len());
    (end > 0).then(|| String::from_utf16_lossy(&buffer[..end]))
}

pub fn windows_version() -> Option<WindowsVersion> {
    let product_options = w!(r"SYSTEM\CurrentControlSet\Control\ProductOptions");
    Some(WindowsVersion {
        major: dword(CURRENT_VERSION, w!("CurrentMajorVersionNumber"))?,
        minor: dword(CURRENT_VERSION, w!("CurrentMinorVersionNumber"))?,
        build: string(CURRENT_VERSION, w!("CurrentBuildNumber"))?
            .parse()
            .ok()?,
        revision: dword(CURRENT_VERSION, w!("UBR")),
        edition: string(CURRENT_VERSION, w!("EditionID")),
        release: string(CURRENT_VERSION, w!("DisplayVersion")),
        workstation: string(product_options, w!("ProductType")).map(|kind| kind == "WinNT"),
    })
}

fn session_info<T: Copy>(class: WTS_INFO_CLASS) -> Option<T> {
    let mut buffer = PWSTR::null();
    let mut len = 0;
    // SAFETY: Windows allocates the buffer; validate the size and free it once.
    unsafe {
        WTSQuerySessionInformationW(None, WTS_CURRENT_SESSION, class, &mut buffer, &mut len)
            .ok()?;
        if buffer.is_null() {
            return None;
        }
        let info = (len as usize >= size_of::<T>()).then(|| buffer.0.cast::<T>().read_unaligned());
        WTSFreeMemory(buffer.0.cast());
        info
    }
}

pub fn session() -> Option<Session> {
    let info = session_info::<WTSINFOEXW>(WTSSessionInfoEx)?;
    if info.Level != 1 {
        return None;
    }
    // SAFETY: the returned level selects the level-1 union member.
    let data = unsafe { info.Data.WTSInfoExLevel1 };
    if data.SessionState == WTSDisconnected {
        return Some(Session::Disconnected);
    }
    match data.SessionFlags as u32 {
        WTS_SESSIONSTATE_LOCK => Some(Session::Locked),
        WTS_SESSIONSTATE_UNLOCK if data.SessionState == WTSActive => Some(Session::Active),
        WTS_SESSIONSTATE_UNLOCK => Some(Session::Other),
        _ => None,
    }
}

pub fn ui_language() -> u16 {
    // SAFETY: this query takes no arguments and returns the UI language ID.
    unsafe { GetUserDefaultUILanguage() }
}

pub fn transport() -> Option<Transport> {
    session_info::<u16>(WTSClientProtocolType).map(|protocol| match protocol {
        0 => Transport::Console,
        2 => Transport::Rdp,
        _ => Transport::Other,
    })
}

pub fn input_desktop() -> Option<Desktop> {
    let mut buffer = [0u16; 128];
    // SAFETY: the desktop is borrowed by the query and closed before returning.
    let result = unsafe {
        let desktop =
            OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS).ok()?;
        let result = GetUserObjectInformationW(
            HANDLE(desktop.0),
            UOI_NAME,
            Some(buffer.as_mut_ptr().cast()),
            size_of_val(&buffer) as u32,
            None,
        );
        let _ = CloseDesktop(desktop);
        result
    };
    result.ok()?;
    let name = wide(&buffer)?;
    Some(if name.eq_ignore_ascii_case("default") {
        Desktop::Default
    } else if name.eq_ignore_ascii_case("winlogon") {
        Desktop::Secure
    } else {
        Desktop::Other
    })
}

pub fn idle_seconds() -> Option<u32> {
    let mut info = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    // SAFETY: the structure is correctly sized and initialized. Tick count wraps at u32.
    unsafe {
        GetLastInputInfo(&mut info)
            .as_bool()
            .then(|| GetTickCount().wrapping_sub(info.dwTime) / 1000)
    }
}

pub fn keyboard() -> Option<Keyboard> {
    // SAFETY: Windows supplies the current window and thread. They may disappear during the query.
    unsafe {
        let window = GetForegroundWindow();
        if window.is_invalid() {
            return None;
        }
        let thread = GetWindowThreadProcessId(window, None);
        if thread == 0 {
            return None;
        }
        let layout = GetKeyboardLayout(thread);
        (!layout.is_invalid()).then(|| Keyboard {
            language_id: layout.0 as usize as u16,
            ime: ImmIsIME(layout).as_bool(),
        })
    }
}

pub fn decimal_separator() -> Option<char> {
    let mut buffer = [0u16; 8];
    // SAFETY: null selects the user default locale and the output slice is writable.
    let len = unsafe { GetLocaleInfoEx(PCWSTR::null(), LOCALE_SDECIMAL, Some(&mut buffer)) };
    (len > 1).then(|| wide(&buffer))??.chars().next()
}

unsafe extern "system" fn collect_monitor(
    monitor: HMONITOR,
    _: HDC,
    _: *mut RECT,
    arg: LPARAM,
) -> BOOL {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: this callback receives an enumerated HMONITOR and the caller's live vector.
    if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        let monitors = unsafe { &mut *(arg.0 as *mut Vec<Monitor>) };
        monitors.push(Monitor {
            rect: info.rcMonitor.into(),
            dpi: None,
            primary: info.dwFlags & MONITORINFOF_PRIMARY != 0,
        });
    }
    BOOL(1)
}

pub fn monitor_dpi(rect: Rect) -> Option<u32> {
    // SAFETY: a non-visible window on this monitor reports its DPI in a PMv2 process.
    unsafe {
        let window: HWND = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            PCWSTR::null(),
            WS_POPUP,
            rect.left,
            rect.top,
            1,
            1,
            None,
            None,
            None,
            None,
        )
        .ok()?;
        let context = GetWindowDpiAwarenessContext(window);
        let per_monitor =
            AreDpiAwarenessContextsEqual(context, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let dpi = per_monitor.as_bool().then(|| GetDpiForWindow(window));
        let _ = DestroyWindow(window);
        dpi.filter(|&dpi| dpi > 0)
    }
}

pub fn monitors() -> Option<Vec<Monitor>> {
    let mut monitors: Vec<Monitor> = Vec::new();
    // SAFETY: enumeration invokes the callback synchronously and the vector stays alive.
    let success = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(collect_monitor),
            LPARAM((&mut monitors as *mut Vec<Monitor>) as isize),
        )
    };
    (success.as_bool() && !monitors.is_empty()).then_some(monitors)
}

fn token_flags() -> Option<(Option<bool>, Option<bool>)> {
    let mut token = Default::default();
    let mut value = 0u32;
    let mut len = 0;
    let mut elevation_type = TOKEN_ELEVATION_TYPE(0);
    // SAFETY: the token is owned. Both queries receive the correct structure and capacity.
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
        let token = Owned(token);
        let elevation = GetTokenInformation(
            token.0,
            TokenElevation,
            Some((&mut value as *mut u32).cast()),
            size_of::<u32>() as u32,
            &mut len,
        )
        .ok()
        .map(|()| value != 0);
        let filtered = GetTokenInformation(
            token.0,
            TokenElevationType,
            Some((&mut elevation_type as *mut TOKEN_ELEVATION_TYPE).cast()),
            size_of::<TOKEN_ELEVATION_TYPE>() as u32,
            &mut len,
        )
        .ok()
        .map(|()| elevation_type == TokenElevationTypeLimited);
        Some((elevation, filtered))
    }
}

pub fn privilege() -> Privilege {
    let (elevated, filtered_token) = token_flags().unwrap_or_default();
    Privilege {
        elevated,
        filtered_token,
        uac_enabled: dword(SYSTEM_POLICIES, w!("EnableLUA")).map(|value| value != 0),
        secure_prompt: dword(SYSTEM_POLICIES, w!("PromptOnSecureDesktop")).map(|value| value != 0),
    }
}

pub fn management() -> Management {
    let (ad, workgroup) = local_join().unwrap_or_default();
    let entra = entra_join();
    let directory = match (ad, workgroup, entra) {
        (true, _, Some(true)) => Some(Directory::Hybrid),
        (true, _, _) => Some(Directory::ActiveDirectory),
        (false, _, Some(true)) => Some(Directory::Entra),
        (false, true, Some(false)) => Some(Directory::Workgroup),
        _ => None,
    };
    let mut registered = BOOL(0);
    // SAFETY: the bool is writable. The absent UPN buffer skips looking up a name.
    let mdm_registered = unsafe { IsDeviceRegisteredWithManagement(&mut registered, None) }
        .ok()
        .map(|()| registered.as_bool());
    Management {
        directory,
        mdm_registered,
    }
}

fn local_join() -> Option<(bool, bool)> {
    let mut name = PWSTR::null();
    let mut status = Default::default();
    // SAFETY: null server means this computer. The name is freed without copying it.
    unsafe {
        let result = NetGetJoinInformation(PCWSTR::null(), &mut name, &mut status);
        if !name.is_null() {
            NetApiBufferFree(Some(name.0.cast()));
        }
        (result == ERROR_SUCCESS.0).then_some((
            status == NetSetupDomainName,
            status == NetSetupWorkgroupName,
        ))
    }
}

fn entra_join() -> Option<bool> {
    // SAFETY: the API provides the optional join record. Only the join type is read.
    unsafe {
        let info = NetGetAadJoinInformation(PCWSTR::null()).ok()?;
        if info.is_null() {
            return Some(false);
        }
        let joined = (*info).joinType == DSREG_DEVICE_JOIN;
        NetFreeAadJoinInformation(Some(info));
        Some(joined)
    }
}

pub fn power() -> Option<Power> {
    let mut status = SYSTEM_POWER_STATUS::default();
    // SAFETY: the output structure is initialized and writable.
    unsafe { GetSystemPowerStatus(&mut status) }.ok()?;
    Some(Power {
        on_ac: match status.ACLineStatus {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        },
        battery_percent: (status.BatteryLifePercent <= 100).then_some(status.BatteryLifePercent),
        battery_saver: status.SystemStatusFlag == 1,
    })
}

pub fn system_directory() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;

    let mut buffer = [0u16; 260];
    // SAFETY: the system API is passed a live buffer and returns a character count.
    let len = unsafe { GetSystemDirectoryW(Some(&mut buffer)) } as usize;
    (len > 0 && len < buffer.len()).then(|| std::ffi::OsString::from_wide(&buffer[..len]).into())
}
