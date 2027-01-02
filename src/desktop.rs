//! The interactive Windows controller. All HWNDs and shell calls stay on one
//! thread. A missing shell (including session zero) must never stop polling.
use crate::{tray::Tray, updates::InstallWait};
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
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
const POWER_CHECK: usize = 2;
struct Installation {
    event: crate::ready::Ready,
    child: OwnedHandle,
    config_hash: String,
}
thread_local! {
    static INSTALL: std::cell::RefCell<Option<Installation>> = const { std::cell::RefCell::new(None) };
    static WAITING: std::cell::RefCell<Option<InstallWait>> = const { std::cell::RefCell::new(None) };
}
static AVAILABLE: AtomicBool = AtomicBool::new(false);
// Keep the requested port separate so a temporary OS assignment never
// becomes the service's fixed port at the next boot.
static PORT: std::sync::OnceLock<crate::DashboardPort> = std::sync::OnceLock::new();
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

pub fn service_installed() {
    // SAFETY: both message strings are static and NUL terminated.
    unsafe {
        MessageBoxW(
            null_mut(),
            w!(
                "WindowsNUTMonitor is installed. Check Windows Services and monitor.log for status and port. If installation left a stopped Manual service, follow the interrupted installation steps in docs/OPERATIONS.md in the latest release ZIP."
            ),
            TITLE,
            MB_ICONINFORMATION,
        );
    }
}

pub fn recovery_failure() {
    // The helper runs without a console. Show one alert after retries end.
    // SAFETY: both message strings are static and NUL terminated.
    unsafe {
        MessageBoxW(
            null_mut(),
            w!(
                "WNC could not confirm monitoring after the update. Check monitor.log and restart WNC if it is stopped."
            ),
            TITLE,
            MB_ICONERROR,
        );
    }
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

pub fn launch(
    dir: &Path,
    server: &crate::Shared,
    port: crate::DashboardPort,
) -> oneshot::Receiver<()> {
    let _ = PORT.set(port);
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

// Only a confirmed request can arm this timer. Never defer an elevation
// prompt across a configuration change or a long pause.
fn stop_waiting(window: HWND) {
    WAITING.take();
    // SAFETY: the timer and button belong to this controller window.
    unsafe {
        KillTimer(window, POWER_CHECK);
        SetDlgItemTextW(window, UNATTENDED as i32, w!("Run &unattended…"));
    }
}

fn wait_for_feeds(window: HWND, wait: InstallWait) -> anyhow::Result<()> {
    wait.check_deadline()?;
    // SAFETY: the owning thread remains responsive during a slow poll.
    unsafe {
        anyhow::ensure!(
            SetTimer(window, POWER_CHECK, 150, None) != 0,
            "Cannot wait for backup power. Try again."
        );
        WAITING.set(Some(wait));
        SetDlgItemTextW(window, UNATTENDED as i32, w!("Cancel install"));
    }
    Ok(())
}

fn try_install(window: HWND, pending: Option<InstallWait>) {
    if let Err(error) = install(window, pending) {
        stop_waiting(window);
        let message: Vec<_> = error.to_string().encode_utf16().chain([0]).collect();
        // SAFETY: message stays alive for the modal call.
        unsafe { MessageBoxW(window, message.as_ptr(), TITLE, MB_ICONWARNING) };
    }
}

// Only the native controller can request elevation. Keep monitoring until
// the elevated installer has secured the destination and registered the service.
fn install(window: HWND, pending: Option<InstallWait>) -> anyhow::Result<()> {
    use anyhow::{Context, ensure};
    use std::os::windows::ffi::OsStrExt;
    ensure!(
        INSTALL.with_borrow(Option::is_none),
        "Installation already in progress."
    );
    let binary: Vec<_> = std::env::current_exe()?
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    let port = PORT.get().context("Monitor unavailable.")?;
    let server = SERVER
        .get()
        .and_then(|weak| weak.upgrade())
        .context("Monitor unavailable.")?;
    let (config, config_hash, event) = {
        let Ok(mut server) = server.try_lock() else {
            // The periodic timer is still armed. A dashboard request may
            // briefly hold the lock while a backup check is in progress.
            let wait = pending.context("Monitor busy. Try again.")?;
            wait.check_deadline()?;
            WAITING.set(Some(wait));
            return Ok(());
        };
        ensure!(!server.updates.busy, "Wait for the update to finish.");
        let wait = pending.unwrap_or_else(|| InstallWait::new(&server.config));
        wait.validate(&server.config)?;
        if server.live.lock().unwrap().checking_feeds() {
            drop(server);
            return wait_for_feeds(window, wait);
        }
        ensure!(
            !server.path.with_added_extension("password").try_exists()?,
            "Legacy password file found. Check folder permissions and restart WNC. For conflicting passwords use --reset-password."
        );
        let hash = crate::config::installation_hash(&server.path, &server.raw)?;
        {
            let live = server.live.lock().unwrap();
            if live.checking_feeds() {
                drop(live);
                drop(server);
                return wait_for_feeds(window, wait);
            }
            ensure!(
                crate::updates::safe_to_install(&live, &server.config),
                "Wait for a fresh online UPS reading and no pending power action."
            );
        }
        // Manual and scheduled updates use the same reservation. Release
        // it on cancelled elevation or when the installer exits early.
        let event = crate::ready::Ready::for_installer()?;
        server.updates.busy = true;
        (server.path.clone(), hash, event)
    };
    stop_waiting(window);
    let args = format!(
        r#"--install-service {} --config "{}" --config-hash {config_hash} {} --ready-event {}"#,
        std::process::id(),
        config.display(),
        port.installer_args(),
        event.name
    );
    let args: Vec<_> = args.encode_utf16().chain([0]).collect();
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        hwnd: window,
        lpVerb: w!("runas"),
        lpFile: binary.as_ptr(),
        lpParameters: args.as_ptr(),
        nShow: SW_HIDE,
        ..Default::default()
    };
    // SAFETY: both strings are NUL-terminated and live throughout the call.
    // SEE_MASK_NOCLOSEPROCESS transfers the child handle to us.
    unsafe {
        if ShellExecuteExW(&mut info) == 0 || info.hProcess.is_null() {
            server.blocking_lock().updates.busy = false;
            anyhow::bail!("Installation cancelled or unavailable. Desktop monitoring continues.");
        }
        INSTALL.set(Some(Installation {
            event,
            config_hash,
            child: OwnedHandle::from_raw_handle(info.hProcess),
        }));
    }
    Ok(())
}

fn installer_ready() -> bool {
    use windows_sys::Win32::{Foundation::WAIT_OBJECT_0, System::Threading::WaitForSingleObject};
    INSTALL.with_borrow_mut(|pending| {
        let Some(install) = pending else { return false };
        let Some(server) = SERVER.get().and_then(|weak| weak.upgrade()) else {
            return false;
        };
        let Ok(mut server) = server.try_lock() else {
            return false;
        };
        // SAFETY: the handle remains owned during this nonblocking wait.
        if unsafe { WaitForSingleObject(install.child.as_raw_handle(), 0) } == WAIT_OBJECT_0 {
            server.updates.busy = false;
            *pending = None;
        } else if crate::config::installation_hash(&server.path, &server.raw)
            .is_ok_and(|hash| hash == install.config_hash)
            && crate::updates::safe_to_install(&server.live.lock().unwrap(), &server.config)
        {
            // A transient stale reading can recover before the timeout.
            // Consume the auto-reset event only after the final checks.
            return install.event.signalled();
        }
        false
    })
}

// Run the installer compiled into this release. The in-app updater replaces
// only the executable. No script or command text comes from the caller.
pub fn run_installer(args: &crate::Args, pid: u32) -> anyhow::Result<()> {
    use anyhow::ensure;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    let mut system = [0; 32768];
    // SAFETY: the system directory buffer is writable for its full length.
    let len = unsafe { GetSystemDirectoryW(system.as_mut_ptr(), system.len() as u32) } as usize;
    ensure!(
        len > 0 && len < system.len(),
        "Cannot locate Windows PowerShell."
    );
    let shell = std::path::PathBuf::from(std::ffi::OsString::from_wide(&system[..len]))
        .join(r"WindowsPowerShell\v1.0\powershell.exe");
    let command = "$ports = @{}; \
        if ($env:WNC_INSTALL_PORT) { $ports.Port = $env:WNC_INSTALL_PORT }; \
        if ($env:WNC_PREFERRED_PORT) { $ports.PreferredPort = $env:WNC_PREFERRED_PORT }; \
        & ([scriptblock]::Create($env:WNC_INSTALL_SCRIPT)) @ports \
        -Binary $env:WNC_BINARY -FromConfig $env:WNC_CONFIG \
        -ConfigHash $env:WNC_CONFIG_HASH -DesktopProcess $env:WNC_DESKTOP \
        -ReadyEvent $env:WNC_EVENT -ShowResult:($env:WNC_SHOW -eq 'true')";
    let status = std::process::Command::new(shell)
        .args(["-NoProfile", "-NonInteractive", "-Command", command])
        .env_remove("PSModulePath")
        .env(
            "WNC_INSTALL_SCRIPT",
            include_str!("../windows/InstallMonitor.ps1"),
        )
        .env("WNC_BINARY", std::env::current_exe()?)
        .env("WNC_CONFIG", args.config.as_ref().unwrap())
        .env("WNC_CONFIG_HASH", args.config_hash.as_ref().unwrap())
        .env(
            "WNC_INSTALL_PORT",
            args.port.map(|p| p.to_string()).unwrap_or_default(),
        )
        .env(
            "WNC_PREFERRED_PORT",
            args.preferred_port
                .map(|p| p.to_string())
                .unwrap_or_default(),
        )
        .env("WNC_DESKTOP", pid.to_string())
        .env("WNC_EVENT", args.ready_event.as_ref().unwrap())
        .env("WNC_SHOW", (!args.no_window).to_string())
        .status()
        .inspect_err(|_| {
            if !args.no_window {
                // SAFETY: both strings are static and NUL terminated.
                unsafe {
                    MessageBoxW(
                        null_mut(),
                        w!("Cannot start Windows PowerShell. Desktop monitoring continues."),
                        TITLE,
                        MB_ICONERROR,
                    );
                }
            }
        })?;
    ensure!(status.success(), "Service installation failed");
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
        let tray = Tray::from_live(&live, previous);
        (previous, tray)
    } else if let Some(sample) = live.telemetry(&server.config) {
        let previous = Tray::previous_for(&server.config, LAST.get());
        (previous, Tray::during_poll(sample, previous))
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
            WM_TIMER if wp == POWER_CHECK => {
                if GetWindowLongW(window, GWL_STYLE) as u32 & WS_DISABLED == 0
                    && let Some(wait) = WAITING.take()
                {
                    try_install(window, Some(wait));
                }
            }
            WM_COMMAND if wp == UNATTENDED && WAITING.with_borrow(Option::is_some) => {
                stop_waiting(window);
            }
            WM_TIMER if wp == 1 => {
                // A modal dialog also dispatches timer messages. Let the
                // user finish with it before closing the owner window.
                if GetWindowLongW(window, GWL_STYLE) as u32 & WS_DISABLED == 0 && installer_ready()
                {
                    DestroyWindow(window);
                } else {
                    refresh(window);
                }
            }
            WM_COMMAND if wp == UNATTENDED => {
                let open = SERVER
                    .get()
                    .and_then(|weak| weak.upgrade())
                    .is_none_or(|server| server.try_lock().map_or(true, |s| s.auth.passwordless()));
                let warning = if open {
                    "\n\nWithout a dashboard password, any local user can control shutdown."
                } else {
                    ""
                };
                let message: Vec<_> = format!("Install WNC as an automatic SYSTEM service before sign-in?\n\nThis closes the desktop monitor and copies saved settings and dashboard access. History and hooks stay here. Use mains power during the switch.{warning}")
                    .encode_utf16().chain([0]).collect();
                if MessageBoxW(
                    window,
                    message.as_ptr(),
                    TITLE,
                    MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING,
                ) == IDYES
                {
                    try_install(window, None);
                }
            }
            WM_CLOSE | WM_COMMAND
                if (message == WM_CLOSE || wp == EXIT) && INSTALL.with_borrow(Option::is_some) =>
            {
                // Only the timer may approve the handoff after rechecking power.
                MessageBoxW(
                    window,
                    w!("Wait for service installation to finish."),
                    TITLE,
                    MB_ICONINFORMATION,
                );
            }
            WM_CLOSE if KEEP_RUNNING.load(Relaxed) => {
                stop_waiting(window);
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
