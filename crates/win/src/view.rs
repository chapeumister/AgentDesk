//! Read-only UI Automation for a window chosen on the local Windows desktop.

use std::io::{self, ErrorKind};
use std::path::Path;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{FILETIME, HWND, LPARAM};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation8, IUIAutomation2, IUIAutomationElement, IUIAutomationTreeWalker,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GA_ROOT, GetAncestor, GetForegroundWindow, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible,
};
use windows::core::{BOOL, PWSTR};

use crate::job::Owned;
use crate::sysinfo::{self, Desktop};

const MAX_WINDOWS: usize = 64;
const MAX_NODES: usize = 48;
const MAX_DEPTH: u8 = 3;
const LABEL_LIMIT: usize = 64;

#[derive(Clone)]
pub struct SelectedWindow {
    id: isize,
    pid: u32,
    created: u64,
    app: String,
    title: String,
    title_identity: Vec<u16>,
}

pub struct Snapshot {
    pub app: String,
    pub controls: Vec<Control>,
    pub truncated: bool,
}

pub struct Control {
    pub depth: u8,
    pub control_type: i32,
    pub label: Option<String>,
    pub protected: bool,
}

impl SelectedWindow {
    /// Resolve a user-selected, normal-privilege desktop window.
    pub fn open(id: isize) -> io::Result<Self> {
        if sysinfo::input_desktop() != Some(Desktop::Default) {
            return Err(unavailable());
        }
        resolve(HWND(id as *mut _))
    }

    pub fn id(&self) -> isize {
        self.id
    }

    pub fn app(&self) -> &str {
        &self.app
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn snapshot(&self) -> io::Result<Snapshot> {
        let window = self.checked_foreground()?;
        let output = self.read_controls(window)?;
        // Discard the snapshot if the operator changed focus or the target was replaced.
        self.checked_foreground()?;
        Ok(output)
    }

    pub fn preview_pixels(&self) -> io::Result<crate::window_image::Pixels> {
        let window = self.checked_foreground()?;
        let pixels = crate::window_image::copy_client(window)?;
        self.checked_foreground()?;
        Ok(pixels)
    }

    fn read_controls(&self, window: HWND) -> io::Result<Snapshot> {
        let _com = ComApartment::open()?;
        let deadline = Instant::now() + Duration::from_millis(1500);
        // SAFETY: COM is initialized on this thread; the HWND was just checked.
        let (root, walker) = unsafe {
            let automation: IUIAutomation2 =
                CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
                    .map_err(io::Error::other)?;
            automation
                .SetConnectionTimeout(200)
                .map_err(io::Error::other)?;
            automation
                .SetTransactionTimeout(200)
                .map_err(io::Error::other)?;
            let root = automation
                .ElementFromHandle(window)
                .map_err(io::Error::other)?;
            let walker = automation.ControlViewWalker().map_err(io::Error::other)?;
            (root, walker)
        };
        let mut output = Snapshot {
            app: self.app.clone(),
            controls: Vec::new(),
            truncated: false,
        };
        let mut remaining = MAX_NODES;
        self.children(&root, &walker, 1, deadline, &mut remaining, &mut output);
        Ok(output)
    }

    fn checked_foreground(&self) -> io::Result<HWND> {
        let current = Self::open(self.id)?;
        if current.pid != self.pid
            || current.created != self.created
            || current.title_identity != self.title_identity
        {
            return Err(unavailable());
        }
        let window = HWND(self.id as *mut _);
        // SAFETY: this query takes no pointers.
        if unsafe { GetForegroundWindow() } != window {
            return Err(unavailable());
        }
        Ok(window)
    }

    fn children(
        &self,
        root: &IUIAutomationElement,
        walker: &IUIAutomationTreeWalker,
        depth: u8,
        deadline: Instant,
        remaining: &mut usize,
        output: &mut Snapshot,
    ) {
        if Instant::now() >= deadline || *remaining == 0 {
            output.truncated = true;
            return;
        }
        // SAFETY: the UIA proxies were created and are used on the same initialized COM thread.
        let mut current = unsafe { walker.GetFirstChildElement(root) }.ok();
        while let Some(node) = current {
            if Instant::now() >= deadline || *remaining == 0 {
                output.truncated = true;
                break;
            }
            *remaining -= 1;
            // SAFETY: each call reads a UIA property through a valid proxy. Restrict the
            // observed tree to the selected process and currently visible controls.
            let control = unsafe {
                let pid_matches = node
                    .CurrentProcessId()
                    .is_ok_and(|pid| pid as u32 == self.pid);
                let visible = node
                    .CurrentIsOffscreen()
                    .is_ok_and(|offscreen| !offscreen.as_bool());
                if pid_matches && visible {
                    let protected = node
                        .CurrentIsPassword()
                        .map_or(true, |password| password.as_bool());
                    let label = if protected {
                        None
                    } else {
                        node.CurrentName()
                            .ok()
                            .map(|name| safe_text(&name.to_string()))
                            .filter(|name| !name.is_empty())
                    };
                    let kind = node.CurrentControlType().map_or(0, |kind| kind.0);
                    Some(Control {
                        depth,
                        control_type: kind,
                        label,
                        protected,
                    })
                } else {
                    None
                }
            };
            if let Some(control) = control {
                let protected = control.protected;
                output.controls.push(control);
                if !protected && depth < MAX_DEPTH {
                    self.children(&node, walker, depth + 1, deadline, remaining, output);
                }
            }
            if Instant::now() >= deadline || *remaining == 0 {
                output.truncated = true;
                break;
            }
            // SAFETY: the node and walker are valid proxies on this COM thread.
            current = unsafe { walker.GetNextSiblingElement(&node) }.ok();
        }
    }
}

pub fn list() -> io::Result<Vec<SelectedWindow>> {
    if sysinfo::input_desktop() != Some(Desktop::Default) {
        return Err(unavailable());
    }
    let mut windows: Vec<SelectedWindow> = Vec::new();
    // SAFETY: EnumWindows executes the callback synchronously before the vector can move.
    let result = unsafe {
        EnumWindows(
            Some(enumerate),
            LPARAM((&mut windows as *mut Vec<SelectedWindow>) as isize),
        )
    };
    if windows.len() < MAX_WINDOWS {
        result.map_err(io::Error::other)?;
    }
    windows.sort_by(|left, right| {
        left.app
            .cmp(&right.app)
            .then_with(|| left.title.cmp(&right.title))
    });
    Ok(windows)
}

unsafe extern "system" fn enumerate(window: HWND, arg: LPARAM) -> BOOL {
    // SAFETY: list passed a live mutable vector as LPARAM for this synchronous call.
    let found = unsafe { &mut *(arg.0 as *mut Vec<SelectedWindow>) };
    if let Ok(item) = resolve(window) {
        found.push(item);
    }
    BOOL(i32::from(found.len() < MAX_WINDOWS))
}

fn resolve(window: HWND) -> io::Result<SelectedWindow> {
    let mut pid = 0;
    let mut title = [0u16; 512];
    // SAFETY: Win32 validates the HWND. The string buffer and PID are writable.
    let count = unsafe {
        if !IsWindowVisible(window).as_bool()
            || IsIconic(window).as_bool()
            || GetAncestor(window, GA_ROOT) != window
            || GetWindowThreadProcessId(window, Some(&mut pid)) == 0
        {
            return Err(unavailable());
        }
        GetWindowTextW(window, &mut title)
    };
    if count <= 0 || count as usize >= title.len() - 1 {
        return Err(unavailable());
    }
    let title_identity = title[..count as usize].to_vec();
    let title = safe_text(&String::from_utf16_lossy(&title_identity));
    if title.is_empty() {
        return Err(unavailable());
    }
    // SAFETY: this opens only a query handle to the window's process, closed by Owned.
    let process = Owned(
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
            .map_err(|_| unavailable())?,
    );
    verify_normal_privilege(&process)?;
    let mut created = FILETIME::default();
    let mut exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    let mut image = [0u16; 1024];
    let mut image_len = image.len() as u32;
    // SAFETY: the handle is valid and each output points to writable storage of the documented size.
    unsafe {
        GetProcessTimes(process.0, &mut created, &mut exited, &mut kernel, &mut user)
            .map_err(io::Error::other)?;
        QueryFullProcessImageNameW(
            process.0,
            PROCESS_NAME_WIN32,
            PWSTR(image.as_mut_ptr()),
            &mut image_len,
        )
        .map_err(io::Error::other)?;
    }
    let path = String::from_utf16_lossy(&image[..image_len as usize]);
    let app = Path::new(&path)
        .file_name()
        .and_then(|name| name.to_str())
        .map(safe_text)
        .filter(|name| !name.is_empty())
        .ok_or_else(unavailable)?;
    // Keep invitation and consent data from the operator's Windows terminal out of the view.
    if ["WindowsTerminal.exe", "OpenConsole.exe", "conhost.exe"]
        .iter()
        .any(|exe| app.eq_ignore_ascii_case(exe))
    {
        return Err(unavailable());
    }
    let created = u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime);
    Ok(SelectedWindow {
        id: window.0 as isize,
        pid,
        created,
        app,
        title,
        title_identity,
    })
}

fn verify_normal_privilege(process: &Owned) -> io::Result<()> {
    let mut token = Default::default();
    let mut elevation = TOKEN_ELEVATION::default();
    let mut size = 0;
    // SAFETY: the requested token is query-only. The TokenElevation buffer is correctly sized.
    unsafe {
        OpenProcessToken(process.0, TOKEN_QUERY, &mut token).map_err(|_| unavailable())?;
        let token = Owned(token);
        GetTokenInformation(
            token.0,
            TokenElevation,
            Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        )
        .map_err(|_| unavailable())?;
    }
    if elevation.TokenIsElevated != 0 {
        return Err(unavailable());
    }
    Ok(())
}

struct ComApartment;

impl ComApartment {
    fn open() -> io::Result<Self> {
        // SAFETY: initialization and uninitialization are paired on this thread.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .map_err(io::Error::other)?;
        Ok(Self)
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        // SAFETY: this guard represents a successful CoInitializeEx on this thread.
        unsafe { CoUninitialize() };
    }
}

fn unavailable() -> io::Error {
    io::Error::new(
        ErrorKind::PermissionDenied,
        "selected window is unavailable on the interactive desktop",
    )
}

fn safe_text(value: &str) -> String {
    value
        .chars()
        .filter(|ch| {
            !ch.is_control() && !matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(LABEL_LIMIT)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::thread::{JoinHandle, spawn};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, ES_PASSWORD, MSG, PM_REMOVE,
        PeekMessageW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WS_CHILD, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
    };
    use windows::core::w;

    #[test]
    fn titles_and_labels_cannot_add_terminal_lines_or_directional_controls() {
        assert_eq!(safe_text("Aplicação\u{202e}\r\n\u{001b}"), "Aplicação");
        assert_eq!(safe_text(&"á".repeat(120)).chars().count(), LABEL_LIMIT);
    }

    struct Fixture {
        id: isize,
        stop: mpsc::Sender<()>,
        thread: Option<JoinHandle<()>>,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = self.stop.send(());
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    #[test]
    #[ignore = "requires a normal-privilege, unlocked Windows desktop"]
    fn a_local_fixture_exposes_ordinary_controls_and_redacts_password_controls() {
        let (ready, open) = mpsc::sync_channel(1);
        let (stop, quit) = mpsc::channel();
        let thread = spawn(move || {
            // SAFETY: the stock window classes exist on the current desktop.
            // This fixture owns every window it creates and never takes focus.
            let window = unsafe {
                CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    w!("STATIC"),
                    w!("AgentDesk view fixture"),
                    WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                    30,
                    30,
                    320,
                    160,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap()
            };
            unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("BUTTON"),
                    w!("Fixture action"),
                    WS_CHILD | WS_VISIBLE,
                    10,
                    10,
                    130,
                    26,
                    Some(window),
                    None,
                    None,
                    None,
                )
                .unwrap();
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("EDIT"),
                    w!("agentdesk-fixture-password"),
                    WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_PASSWORD as u32),
                    10,
                    45,
                    130,
                    24,
                    Some(window),
                    None,
                    None,
                    None,
                )
                .unwrap();
            }
            if ready.send(window.0 as isize).is_ok() {
                let mut message = MSG::default();
                while matches!(quit.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                    // SAFETY: the fixture thread pumps messages for the windows it owns.
                    unsafe {
                        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                            let _ = TranslateMessage(&message);
                            DispatchMessageW(&message);
                        }
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            // SAFETY: this is the creating thread; destroying the parent also destroys children.
            let _ = unsafe { DestroyWindow(window) };
        });
        let fixture = Fixture {
            id: open.recv_timeout(Duration::from_secs(5)).unwrap(),
            stop,
            thread: Some(thread),
        };
        let window = SelectedWindow::open(fixture.id).unwrap();
        let hwnd = HWND(fixture.id as *mut _);
        let preview = crate::window_image::copy_client(hwnd).unwrap();
        assert!(preview.width > 0 && preview.height > 0);
        assert_eq!(
            preview.bgra.len(),
            usize::from(preview.width) * usize::from(preview.height) * 4
        );
        let mut snapshot = window.read_controls(hwnd).unwrap();
        // The first accessibility-provider startup on a busy desktop can
        // consume the query's deadline even though the test controls are live.
        if snapshot.truncated {
            snapshot = window.read_controls(hwnd).unwrap();
        }
        assert!(
            snapshot
                .controls
                .iter()
                .any(|node| node.label.as_deref() == Some("Fixture action"))
        );
        assert!(
            snapshot
                .controls
                .iter()
                .any(|node| node.protected && node.label.is_none())
        );
        assert!(
            snapshot
                .controls
                .iter()
                .all(|node| node.label.as_deref() != Some("agentdesk-fixture-password"))
        );
    }
}
