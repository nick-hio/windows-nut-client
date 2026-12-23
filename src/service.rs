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
    if handle.set_service_status(status.clone()).is_err() {
        return;
    }
    let mut args: crate::Args = clap::Parser::parse();
    args.ready_event = arguments
        .into_iter()
        .filter_map(|s| s.into_string().ok())
        .find(|s| s.starts_with("Global\\WNC-Ready-"));
    if crate::run(args, async move {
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
