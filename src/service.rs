use windows_service::{
    define_windows_service,
    service::{
        ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus,
        ServiceType,
    },
    service_control_handler::{self, ServiceControlHandlerResult},
    service_dispatcher,
};

pub const NAME: &str = "WindowsNUTMonitor";
pub const INSTALL_EVENT: &str = r"Global\WNC-Ready-Install-";

// A desktop copy uses a different config lock. Even a stopped service
// could restart automatically while the desktop is monitoring.
#[cfg(not(feature = "test-recorder"))]
pub fn installed() -> windows_service::Result<bool> {
    use windows_service::{
        service::ServiceAccess,
        service_manager::{ServiceManager, ServiceManagerAccess},
    };
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
    match manager.open_service(NAME, ServiceAccess::QUERY_STATUS) {
        Ok(_) => Ok(true),
        Err(windows_service::Error::Winapi(e))
            if e.raw_os_error()
                == Some(windows_sys::Win32::Foundation::ERROR_SERVICE_DOES_NOT_EXIST as i32) =>
        {
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

define_windows_service!(entry, main);
pub fn start() -> anyhow::Result<()> {
    Ok(service_dispatcher::start(NAME, entry)?)
}
fn main(arguments: Vec<std::ffi::OsString>) {
    let (stop, mut wait) = tokio::sync::watch::channel(false);
    let Ok(handle) = service_control_handler::register(NAME, move |event| {
        match event {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                stop.send_replace(true);
            }
            ServiceControl::Interrogate => {}
            _ => return ServiceControlHandlerResult::NotImplemented,
        }
        ServiceControlHandlerResult::NoError
    }) else {
        return;
    };
    let mut status = ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: ServiceState::Running,
        controls_accepted: ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint: Default::default(),
        process_id: None,
    };
    let mut args: crate::Args = clap::Parser::parse();
    args.ready_event = arguments
        .into_iter()
        .filter_map(|s| s.into_string().ok())
        .find(|s| s.starts_with("Global\\WNC-Ready-"));
    if handle.set_service_status(status.clone()).is_err() {
        return;
    }
    let launch_event = args.ready_event.clone();
    let result = (|| -> anyhow::Result<()> {
        if let Some(name) = args
            .ready_event
            .as_deref()
            .filter(|s| s.starts_with(INSTALL_EVENT))
            && !standby(name, wait.clone())?
        {
            return Ok(());
        }
        if *wait.borrow() {
            return Ok(());
        }
        crate::run(args, async move {
            let _ = wait.changed().await;
        })
    })();
    // A controlled rejection belongs to the waiting helper. Do not queue
    // an SCM restart of the rejected image while rollback is replacing it.
    if result.is_err()
        && !launch_event
            .as_deref()
            .is_some_and(crate::ready::Ready::awaiting_candidate)
    {
        status.exit_code = ServiceExitCode::Win32(1);
    }
    status.current_state = ServiceState::Stopped;
    status.controls_accepted = ServiceControlAccept::empty();
    let _ = handle.set_service_status(status);
}

// Check the actual SYSTEM environment before the installer requests desktop
// exit. No polling worker, listener or shutdown action runs during this check.
fn standby(name: &str, mut stop: tokio::sync::watch::Receiver<bool>) -> anyhow::Result<bool> {
    use crate::ready::Ready;
    let activation = Ready::activation(name)?;
    // An approved handoff can restart an expired standby. In that case go
    // straight to monitoring, even if mains power has since changed.
    if activation.signalled() {
        return Ok(true);
    }
    let mut check: crate::Args = clap::Parser::parse();
    check.check = true;
    check.check_service = name.starts_with(r"Global\WNC-Ready-Install-Desktop-");
    crate::run(check, async {
        let _ = stop.changed().await;
    })
    .inspect_err(|error| {
        let reason = error.downcast_ref::<crate::Preflight>().map_or(
            "Check config.yaml and .env for invalid or missing settings.",
            |e| e.0,
        );
        if let Ok(exe) = std::env::current_exe() {
            let _ = std::fs::write(exe.with_file_name("preflight.error"), reason);
        }
    })?;
    if *stop.borrow() {
        return Ok(false);
    }
    Ready::signal(name)?;
    // Allow 60 seconds for approval plus time for the desktop to exit.
    // Stop standby if the installer disappears before activation.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
    while !*stop.borrow() {
        if activation.signalled() {
            return Ok(true);
        }
        if std::time::Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Ok(false)
}
