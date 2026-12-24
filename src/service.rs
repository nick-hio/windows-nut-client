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
    // Open the gate before reporting Running. The installer verifies SCM
    // startup while the desktop still owns polling and shutdown decisions.
    let activation = args
        .ready_event
        .as_deref()
        .filter(|name| name.starts_with(r"Global\WNC-Ready-Install-Desktop-"))
        .map(crate::ready::Ready::activation)
        .transpose();
    let Ok(activation) = activation else { return };
    if handle.set_service_status(status.clone()).is_err() {
        return;
    }
    let mut activated = activation.is_none();
    if let Some(event) = activation {
        // An interrupted installer must not leave an idle service reported
        // as Running indefinitely. The normal approval timeout is 60 s.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
        while !*wait.borrow() && std::time::Instant::now() < deadline {
            if event.signalled() {
                activated = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
    let stopped = *wait.borrow();
    if activated
        && !stopped
        && crate::run(args, async move {
            let _ = wait.changed().await;
        })
        .is_err()
    {
        status.exit_code = ServiceExitCode::Win32(1);
    }
    status.current_state = ServiceState::Stopped;
    status.controls_accepted = ServiceControlAccept::empty();
    let _ = handle.set_service_status(status);
}
