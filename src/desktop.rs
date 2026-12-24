//! The interactive Windows controller. All HWNDs and shell calls stay on one
//! thread. A missing shell (including session zero) must never stop polling.
use crate::tray::Tray;
use std::{
    path::Path,
    ptr::{null, null_mut},
    sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
};
use tokio::sync::oneshot;
use windows_sys::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
        Graphics::Gdi::{COLOR_BTNFACE, DEFAULT_GUI_FONT, GetStockObject},
        System::{
            Console::{FreeConsole, GetConsoleProcessList},
            LibraryLoader::GetModuleHandleW,
            RemoteDesktop::ProcessIdToSessionId,
        },
        UI::{Shell::*, WindowsAndMessaging::*},
    },
    core::w,
};

const TITLE: *const u16 = w!("Windows NUT Client");
const TRAY: u32 = WM_APP + 1;
const OPEN: usize = 100;
const EXIT: usize = 101;
const UNATTENDED: usize = 102;
thread_local! {
    static INSTALL: std::cell::RefCell<Option<crate::ready::Ready>> = const { std::cell::RefCell::new(None) };
}
static AVAILABLE: AtomicBool = AtomicBool::new(false);
static ADDRESS: std::sync::OnceLock<std::net::SocketAddr> = std::sync::OnceLock::new();
static KEEP_RUNNING: AtomicBool = AtomicBool::new(true);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

pub fn interactive() -> bool {
    let mut session = 0;
    unsafe { ProcessIdToSessionId(std::process::id(), &mut session) != 0 && session != 0 }
}

fn owns_console() -> bool {
    let mut process = 0;
    unsafe { GetConsoleProcessList(&mut process, 1) == 1 }
}

pub fn startup_failure() {
    // A console opened by Explorer closes as soon as main returns. Do not
    // display raw parser errors, since they can contain credentials.
    if owns_console() {
        unsafe {
            MessageBoxW(
                null_mut(),
                w!(
                    "Cannot start monitoring. Check for another running copy, then verify config.yaml, .env and folder permissions."
                ),
                TITLE,
                MB_ICONERROR,
            );
        }
    }
}

pub fn available() -> bool {
    AVAILABLE.load(Relaxed)
}

pub fn set_keep_running(keep: bool) {
    KEEP_RUNNING.store(keep, Relaxed);
}

pub fn dashboard_ready(mut address: std::net::SocketAddr) {
    if address.ip().is_unspecified() {
        address.set_ip(if address.is_ipv4() {
            std::net::Ipv4Addr::LOCALHOST.into()
        } else {
            std::net::Ipv6Addr::LOCALHOST.into()
        });
    }
    let _ = ADDRESS.set(address);
}

static SERVER: std::sync::OnceLock<std::sync::Weak<tokio::sync::Mutex<crate::Server>>> =
    std::sync::OnceLock::new();
thread_local! { static LAST: std::cell::Cell<Option<Tray>> = const { std::cell::Cell::new(None) }; }

pub fn launch(dir: &Path, server: &crate::Shared) -> oneshot::Receiver<()> {
    let _ = SERVER.set(std::sync::Arc::downgrade(server));
    let (exit, receiver) = oneshot::channel();
    let directory = dir.to_owned();
    let result = std::thread::Builder::new()
        .name("desktop".into())
        .spawn(move || {
            if run() {
                let _ = exit.send(());
            } else {
                crate::log::record(
                    &directory,
                    "Desktop unavailable. Monitoring continues. Use Task Manager to stop it.",
                );
            }
        });
    if let Err(error) = result {
        crate::log::record(dir, format_args!("Cannot start desktop: {error}"));
    }
    receiver
}

fn run() -> bool {
    // SAFETY: the class and strings remain valid for the process lifetime.
    // The message loop owns the window, button and icon until it exits.
    unsafe {
        let instance = GetModuleHandleW(null());
        let png = include_bytes!("../windows/icon.png");
        let icon = CreateIconFromResourceEx(png.as_ptr(), png.len() as u32, 1, 0x30000, 0, 0, 0);
        let icon = if icon.is_null() {
            LoadIconW(null_mut(), IDI_APPLICATION)
        } else {
            icon
        };
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            hIcon: icon,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: (COLOR_BTNFACE + 1) as _,
            lpszClassName: w!("WindowsNUTController"),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return false;
        }
        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Relaxed);
        let style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let mut rect = windows_sys::Win32::Foundation::RECT {
            left: 0,
            top: 0,
            right: 456,
            bottom: 84,
        };
        AdjustWindowRect(&mut rect, style, 0);
        let window = CreateWindowExW(
            0,
            class.lpszClassName,
            TITLE,
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            rect.right - rect.left,
            rect.bottom - rect.top,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if window.is_null() {
            return false;
        }
        for (command, label, left, width, style) in [
            (OPEN, w!("&Open dashboard"), 20, 166, BS_DEFPUSHBUTTON),
            (UNATTENDED, w!("Run &unattended…"), 198, 144, BS_PUSHBUTTON),
            (EXIT, w!("E&xit"), 354, 82, BS_PUSHBUTTON),
        ] {
            let button = CreateWindowExW(
                0,
                w!("BUTTON"),
                label,
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | style as u32,
                left,
                22,
                width,
                40,
                window,
                command as _,
                instance,
                null(),
            );
            if button.is_null() {
                DestroyWindow(window);
                return false;
            }
            SendMessageW(
                button,
                WM_SETFONT,
                GetStockObject(DEFAULT_GUI_FONT) as usize,
                1,
            );
        }
        // Detach only once there is a working replacement for the console.
        AVAILABLE.store(true, Relaxed);
        if owns_console() {
            FreeConsole();
        } else {
            use std::io::Write;
            let _ = writeln!(
                std::io::stderr(),
                "Monitoring. Use tray Exit or Ctrl+C to stop."
            );
        }
        ShowWindow(window, SW_SHOWNORMAL);
        notify(window, NIM_ADD);
        SetTimer(window, 1, 1000, None);
        let mut msg = MSG::default();
        loop {
            match GetMessageW(&mut msg, null_mut(), 0, 0) {
                -1 => {
                    DestroyWindow(window);
                    return false;
                }
                0 => return true,
                _ if IsDialogMessageW(window, &msg) == 0 => {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                _ => {}
            }
        }
    }
}

// Only the native controller can request elevation. Keep monitoring until
// the elevated installer has secured the destination and registered the service.
fn install(window: HWND) -> anyhow::Result<()> {
    use anyhow::{Context, ensure};
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

    let binary = std::env::current_exe()?;
    let script = binary.with_file_name("windows").join("InstallMonitor.ps1");
    ensure!(
        std::fs::read_to_string(&script).is_ok_and(|s| s.replace("\r\n", "\n")
            == include_str!("../windows/InstallMonitor.ps1").replace("\r\n", "\n")),
        "Extract the matching WNC release, including windows\\InstallMonitor.ps1."
    );
    let address = ADDRESS.get().context("Wait for the dashboard to start.")?;
    let server = SERVER
        .get()
        .and_then(|weak| weak.upgrade())
        .context("Monitor unavailable.")?;
    let config = {
        let server = server.try_lock().context("Monitor busy. Try again.")?;
        ensure!(!server.updates.busy, "Wait for the update to finish.");
        server.path.clone()
    };
    let event = crate::ready::Ready::create()?;
    let args = format!(
        r#"-NoProfile -ExecutionPolicy Bypass -File "{}" -Binary "{}" -FromConfig "{}" -Port {} -DesktopProcess {} -ReadyEvent {} -ShowResult"#,
        script.display(),
        binary.display(),
        config.display(),
        address.port(),
        std::process::id(),
        event.name
    );
    let args: Vec<_> = args.encode_utf16().chain([0]).collect();
    let mut system = [0; 32768];
    // SAFETY: the system directory buffer is writable, and both command
    // strings stay NUL-terminated and live throughout ShellExecuteW.
    unsafe {
        let len = GetSystemDirectoryW(system.as_mut_ptr(), system.len() as u32) as usize;
        ensure!(
            len > 0 && len < system.len(),
            "Cannot locate Windows PowerShell."
        );
        let shell: Vec<_> = system[..len]
            .iter()
            .copied()
            .chain(r"\WindowsPowerShell\v1.0\powershell.exe".encode_utf16())
            .chain([0])
            .collect();
        ensure!(
            ShellExecuteW(
                window,
                w!("runas"),
                shell.as_ptr(),
                args.as_ptr(),
                null(),
                SW_SHOWNORMAL
            ) as usize
                > 32,
            "Installation cancelled or unavailable. Desktop monitoring continues."
        );
    }
    INSTALL.set(Some(event));
    Ok(())
}

fn refresh(window: HWND) {
    // Never wait on a save or block the monitor on Explorer.
    let Some(server) = SERVER.get().and_then(|weak| weak.upgrade()) else {
        return;
    };
    let Ok(server) = server.try_lock() else {
        return;
    };
    let notifications = server.config.notifications;
    let Ok(live) = server.live.try_lock() else {
        return;
    };
    let (previous, tray) = if live.fresh(&server.config) {
        let previous = Tray::previous_for(&server.config, LAST.get());
        let tray = Tray::new(&live.sample, live.decision(&server.config).action, previous);
        (previous, tray)
    } else {
        let Some(last) = LAST.get() else { return };
        (Some(last), last.expire())
    };
    drop(live);
    drop(server);
    if previous == Some(tray) {
        return;
    }
    let message = tray.alert(previous).filter(|_| notifications);
    LAST.set(Some(tray));
    if !update_icon(window, NIM_MODIFY, message) && !update_icon(window, NIM_ADD, message) {
        LAST.set(previous);
    }
}

fn notify(window: HWND, action: u32) -> bool {
    update_icon(window, action, None)
}

fn wide(buffer: &mut [u16], text: &str) {
    let limit = buffer.len().saturating_sub(1);
    for (dest, ch) in buffer.iter_mut().take(limit).zip(text.encode_utf16()) {
        *dest = ch;
    }
}

fn update_icon(window: HWND, action: u32, message: Option<&str>) -> bool {
    // SAFETY: only called for the controller HWND, during its lifetime.
    unsafe {
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: window,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: TRAY,
            hIcon: GetClassLongPtrW(window, GCLP_HICON) as _,
            ..Default::default()
        };
        let mut icon = null_mut();
        if let Some(tray) = LAST.get().filter(|_| action != NIM_DELETE) {
            wide(&mut data.szTip, &tray.tip());
            let pixels = tray.pixels();
            let mask = [0xffu8; 128];
            icon = CreateIcon(
                null_mut(),
                32,
                32,
                1,
                32,
                mask.as_ptr(),
                pixels.as_ptr().cast(),
            );
            if !icon.is_null() {
                data.hIcon = icon;
            }
        } else {
            wide(&mut data.szTip, "Windows NUT Client");
        }
        if let Some(message) = message {
            data.uFlags |= NIF_INFO;
            data.dwInfoFlags = NIIF_INFO;
            wide(&mut data.szInfoTitle, "Windows NUT Client");
            wide(&mut data.szInfo, message);
        }
        let updated = Shell_NotifyIconW(action, &data) != 0;
        if !icon.is_null() {
            DestroyIcon(icon);
        }
        updated
    }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    // SAFETY: Windows dispatches messages on the owning desktop thread.
    // No pointers from message parameters are dereferenced.
    unsafe {
        match message {
            WM_TIMER if wp == 1 => {
                if INSTALL
                    .with_borrow(|event| event.as_ref().is_some_and(crate::ready::Ready::signalled))
                {
                    DestroyWindow(window);
                } else {
                    refresh(window);
                }
            }
            WM_COMMAND if wp == UNATTENDED => {
                if MessageBoxW(
                    window,
                    w!(
                        "Install WNC as an automatic SYSTEM service before sign-in?\n\nThis closes the desktop monitor and copies saved settings and dashboard access. History and hooks stay here. Use mains power during the switch."
                    ),
                    TITLE,
                    MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING,
                ) == IDYES
                    && let Err(error) = install(window)
                {
                    let message: Vec<_> = error.to_string().encode_utf16().chain([0]).collect();
                    MessageBoxW(window, message.as_ptr(), TITLE, MB_ICONWARNING);
                }
            }
            WM_CLOSE if KEEP_RUNNING.load(Relaxed) => {
                // Never hide the only way out if Explorer is unavailable.
                if notify(window, NIM_MODIFY) || notify(window, NIM_ADD) {
                    ShowWindow(window, SW_HIDE);
                } else {
                    ShowWindow(window, SW_MINIMIZE);
                }
            }
            WM_DESTROY => {
                AVAILABLE.store(false, Relaxed);
                notify(window, NIM_DELETE);
                PostQuitMessage(0);
            }
            TRAY if lp as u32 == WM_LBUTTONUP => {
                ShowWindow(window, SW_RESTORE);
                SetForegroundWindow(window);
            }
            TRAY if lp as u32 == WM_RBUTTONUP => {
                let menu = CreatePopupMenu();
                let mut cursor = POINT::default();
                GetCursorPos(&mut cursor);
                AppendMenuW(menu, MF_STRING, OPEN, w!("Open dashboard"));
                AppendMenuW(menu, MF_STRING, EXIT, w!("Exit"));
                SetForegroundWindow(window);
                TrackPopupMenu(menu, TPM_RIGHTBUTTON, cursor.x, cursor.y, 0, window, null());
                PostMessageW(window, WM_NULL, 0, 0);
                DestroyMenu(menu);
            }
            WM_COMMAND if wp == EXIT => {
                // The window button is next to Open dashboard. The explicit
                // tray command (no control HWND) exits without another prompt.
                if lp == 0
                    || MessageBoxW(
                        window,
                        w!("Stop UPS monitoring and exit?"),
                        TITLE,
                        MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING,
                    ) == IDYES
                {
                    DestroyWindow(window);
                }
            }
            WM_COMMAND if wp == OPEN => {
                if ADDRESS.get().is_none() {
                    MessageBoxW(
                        window,
                        w!("Dashboard unavailable. Check monitor.log."),
                        TITLE,
                        MB_ICONWARNING,
                    );
                } else {
                    let url: Vec<_> = format!("http://{}/\0", ADDRESS.get().unwrap())
                        .encode_utf16()
                        .collect();
                    if ShellExecuteW(
                        window,
                        w!("open"),
                        url.as_ptr(),
                        null(),
                        null(),
                        SW_SHOWNORMAL,
                    ) as usize
                        <= 32
                    {
                        MessageBoxW(window, url.as_ptr(), TITLE, MB_ICONINFORMATION);
                    }
                }
            }
            id if id != 0 && id == TASKBAR_CREATED.load(Relaxed) => {
                if !notify(window, NIM_ADD) && !notify(window, NIM_MODIFY) {
                    ShowWindow(window, SW_RESTORE);
                }
            }
            _ => return DefWindowProcW(window, message, wp, lp),
        }
    }
    0
}
