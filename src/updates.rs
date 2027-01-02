//! Stage and validate while the monitor is running. Only transfer ownership
//! after confirming fresh mains power under the same lock as the poller.
use crate::{Reply, Shared, monitor::Action, nut::Power};
use anyhow::{Context, Result, ensure};
use axum::{
    Json,
    http::{HeaderMap, StatusCode},
};
use chrono::{Datelike, Local};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Seek, Write},
    path::Path,
    time::{Duration, Instant},
};
use tokio::sync::watch;

pub(crate) const CURRENT: &str = match option_env!("WNC_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};
const REPO: &str = "nick-hio/windows-nut-client";
const SUPPORTED: bool = cfg!(all(
    windows,
    target_arch = "x86_64",
    not(feature = "test-recorder")
));

#[derive(Serialize)]
pub struct State {
    current: &'static str,
    latest: Option<String>,
    rollback: Option<String>,
    supported: bool,
    pub install_paused: bool,
    can_resume: bool,
    pub busy: bool,
    pub restarting: bool,
    installing: bool,
    // The UI fingerprint survives a reboot. A handoff adds a unique event suffix.
    pub update_id: String,
    #[serde(skip)]
    pub accepted_at: Option<Instant>,
    message: String,
    #[serde(skip)]
    restart: watch::Sender<bool>,
}
// v0.2.222 only records a rejection after the candidate exits. Protect
// its backup even if startup is interrupted before the dashboard binds.
#[cfg(any(windows, test))]
pub fn protect_legacy_candidate(path: &Path) -> Result<()> {
    let marker = path.with_added_extension("rollback");
    if !std::fs::read_to_string(&marker).is_ok_and(|version| version == CURRENT) {
        crate::config::write(&marker, CURRENT)?;
    }
    Ok(())
}

// The weekly schedule uses the monitor clock, even for a remote browser.
fn monitor_zone() -> String {
    let offset = Local::now().format("UTC%:z").to_string();
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Time::{
            GetTimeZoneInformation, TIME_ZONE_ID_INVALID, TIME_ZONE_INFORMATION,
        };
        let mut zone = TIME_ZONE_INFORMATION::default();
        // SAFETY: Windows writes one time zone record into the supplied buffer.
        let state = unsafe { GetTimeZoneInformation(&mut zone) };
        if state != TIME_ZONE_ID_INVALID {
            let name = if state == 2 {
                zone.DaylightName
            } else {
                zone.StandardName
            };
            let name = String::from_utf16_lossy(&name);
            let name = name.trim_end_matches('\0');
            if !name.is_empty() {
                return format!("{name} ({offset})");
            }
        }
    }
    offset
}

// Login probes are public. Identify the assets a tab needs to refresh
// without publishing the running release number or a hash of that number.
fn dashboard_id() -> String {
    let hash = Sha256::new()
        .chain_update(crate::I18N.as_bytes())
        .chain_update(include_bytes!("../client/static/i18next.min.js").as_slice())
        .chain_update(include_bytes!("../client/static/index.html").as_slice())
        .chain_update(include_bytes!("../client/static/style.css").as_slice())
        .chain_update(include_bytes!("../client/static/controls.js").as_slice())
        .chain_update(include_bytes!("../client/static/history.js").as_slice())
        .chain_update(include_bytes!("../client/static/traversal.js").as_slice())
        .chain_update(include_bytes!("../client/static/themes.js").as_slice())
        .chain_update(include_bytes!("../client/static/themes.css").as_slice())
        .chain_update(include_bytes!("../client/static/app.js").as_slice())
        .finalize();
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

impl State {
    // An open v0.2.222 tab signs in again without fetching the new scripts.
    // It only understands message and shows Install whenever latest is set.
    pub fn status(&self) -> serde_json::Value {
        let mut status = serde_json::json!(self);
        status["time_zone"] = monitor_zone().into();
        if self.install_paused {
            status["latest"] = serde_json::Value::Null;
            let advice = if self.can_resume {
                // Current dashboards already have the recovery controls.
                status["recovery_message"] =
                    format!("Installs and history cleanup paused. {}", self.message).into();
                "Reload to show recovery controls."
            } else {
                "Manual recovery required."
            };
            status["message"] = format!(
                "Installs and history cleanup paused. {advice} {}",
                self.message
            )
            .into();
        }
        status
    }

    pub fn new(restart: watch::Sender<bool>, path: &Path, updating: bool) -> Self {
        // New helpers mark the candidate before handoff. On a legacy
        // upgrade the candidate protects itself before loading settings.
        let marker = std::fs::read_to_string(path.with_added_extension("rollback"));
        let can_resume = marker.as_deref().is_ok_and(names_current);
        let (rollback, pause) = match marker {
            Ok(_) if can_resume => (None, Some("The rollback marker names this version.")),
            Ok(tag) if newer(&tag).is_err() => (None, Some("Invalid rollback marker.")),
            Ok(tag) => (Some(tag), None),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (None, None),
            Err(_) => (None, Some("Cannot read the rollback marker.")),
        };
        if !updating && let Some(reason) = pause {
            crate::log::record(
                path.parent().unwrap(),
                format_args!("{reason} Installs and history cleanup paused. See OPERATIONS.md."),
            );
        }
        Self {
            current: CURRENT,
            latest: None,
            rollback: rollback.and_then(|tag| newer(&tag).ok().flatten()),
            supported: SUPPORTED,
            install_paused: pause.is_some(),
            can_resume,
            busy: updating,
            restarting: false,
            installing: false,
            update_id: dashboard_id(),
            accepted_at: None,
            message: String::new(),
            restart,
        }
    }
}
#[derive(Deserialize)]
pub struct Request {
    install: bool,
}

pub async fn request(
    axum::extract::State(app): axum::extract::State<Shared>,
    headers: HeaderMap,
    Json(request): Json<Request>,
) -> Reply {
    let mut server = app.lock().await;
    server.authorize(&headers)?;
    if server.updates.busy {
        return Err((StatusCode::CONFLICT, "Update already in progress".into()));
    }
    launch(app.clone(), &mut server, request.install, None);
    Ok(Json(server.updates.status()))
}

fn names_current(tag: &str) -> bool {
    tag.strip_prefix('v').unwrap_or(tag) == CURRENT
}

// A late helper and an operator can both confirm the same version.
// Never clear a different decision, even while retrying a sharing violation.
fn clear_rollback(path: &Path, version: &str) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};
    let result = std::fs::read_to_string(path).and_then(|tag| {
        if tag != version && tag.strip_prefix('v') != Some(version) {
            return Err(Error::other("Rollback marker changed"));
        }
        std::fs::remove_file(path)
    });
    match result {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

#[derive(Deserialize)]
pub struct Resume {
    version: String,
    revision: String,
}

// Keeping this version can prune history and allow a future install to
// replace the backup. Bind confirmation to the exact settings shown.
pub async fn resume(
    axum::extract::State(app): axum::extract::State<Shared>,
    headers: HeaderMap,
    Json(request): Json<Resume>,
) -> Reply {
    fn conflict(reason: &str) -> crate::ApiError {
        (StatusCode::CONFLICT, reason.to_owned())
    }
    let verify = |server: &crate::Server| {
        server.authorize(&headers)?;
        if !server.updates.install_paused
            || !server.updates.can_resume
            || server.updates.busy
            || request.version != CURRENT
            || request.revision != server.revision()
        {
            return Err(conflict("Update or settings changed. Reopen Preferences."));
        }
        Ok(())
    };
    let storage = || conflict("Cannot confirm saved history. Check storage and retry.");
    let power = || {
        conflict(
            "Wait until a recent reading confirms mains power, no power action is pending and any required NUT registration is complete.",
        )
    };
    let (config, ack) = {
        let server = app.lock().await;
        verify(&server)?;
        let live = server.live.lock().unwrap();
        check_restart_power(&live, &server.config).map_err(|_| power())?;
        (
            server.config.clone(),
            live.history.checkpoint().map_err(|_| storage())?.1,
        )
    };
    // Let status, logout and edits proceed while the writer catches up.
    if !tokio::task::spawn_blocking(move || ack.recv_timeout(Duration::from_secs(3)))
        .await
        .is_ok_and(|saved| saved == Ok(true))
    {
        return Err(storage());
    }
    let mut server = app.lock_owned().await;
    verify(&server)?;
    if !std::sync::Arc::ptr_eq(&server.config, &config) {
        return Err(conflict("Settings changed. Reopen Preferences."));
    }
    tokio::task::spawn_blocking(move || {
        server
            .auth
            .identity()
            .and_then(|id| verify_inputs(&server.path, &server.raw, &server.secrets, &id))
            .map_err(|_| {
                conflict(
                    "Cannot verify saved settings, credentials or storage. Run wnc.exe --check.",
                )
            })?;
        if server
            .path
            .with_added_extension("update")
            .try_exists()
            .unwrap_or(true)
        {
            return Err(storage());
        }
        check_restart_power(&server.live.lock().unwrap(), &config).map_err(|_| power())?;
        let marker = server.path.with_added_extension("rollback");
        let archive = server.archive.as_mut().ok_or_else(storage)?;
        // can_resume means this process saw its own marker at startup.
        // A late helper may have cleared it before or during confirmation.
        clear_rollback(&marker, CURRENT).map_err(|_| {
            conflict("Check the rollback marker. Follow the manual recovery steps.")
        })?;
        archive.resume_retention(&config);
        server.updates.install_paused = false;
        server.updates.can_resume = false;
        server.updates.rollback = None;
        server.updates.message = "Recovery complete".into();
        #[cfg(windows)]
        crate::config::migrate_env(server.path.parent().unwrap());
        crate::log::record(
            server.path.parent().unwrap(),
            "Operator confirmed update recovery",
        );
        Ok(Json(server.updates.status()))
    })
    .await
    .map_err(|_| conflict("Could not confirm update recovery."))?
}

#[derive(Default)]
struct Pending(Option<(crate::config::Schedule, String, Instant)>);

impl Pending {
    fn take_due(
        &mut self,
        schedule: &crate::config::Schedule,
        now: chrono::DateTime<Local>,
        last: Option<&str>,
        busy: bool,
    ) -> Option<(String, Instant)> {
        let window = now.format("%Y-%m-%d %H:%M").to_string();
        if self
            .0
            .as_ref()
            .is_some_and(|(s, _, deadline)| s != schedule || Instant::now() >= *deadline)
        {
            self.0 = None;
        }
        if self.0.is_none()
            && schedule.enabled
            && schedule.day == now.weekday().num_days_from_sunday()
            && schedule.time == now.format("%H:%M").to_string()
            && last != Some(&window)
        {
            self.0 = Some((
                schedule.clone(),
                window,
                Instant::now() + Duration::from_secs(3600),
            ));
        }
        if busy {
            return None;
        }
        self.0
            .take()
            .map(|(_, window, deadline)| (window, deadline))
    }
}

#[test]
fn lost_legacy_helper_keeps_installs_paused_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    let marker = path.with_added_extension("rollback");
    for prior in [None, Some("0.1.0"), Some(CURRENT)] {
        if let Some(version) = prior {
            std::fs::write(&marker, version).unwrap();
        }
        protect_legacy_candidate(&path).unwrap();
        let candidate = State::new(watch::channel(false).0, &path, true);
        assert!(candidate.busy && candidate.install_paused);
        assert!(State::new(watch::channel(false).0, &path, false).install_paused);
    }
}

#[test]
fn rejected_binary_cannot_overwrite_its_backup_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    let marker = path.with_added_extension("rollback");
    let restart = || State::new(watch::channel(false).0, &path, false);
    std::fs::write(&marker, CURRENT).unwrap();
    assert!(restart().install_paused && restart().can_resume);
    std::fs::write(&marker, "0.9999.1").unwrap();
    let restored = restart();
    assert!(!restored.install_paused);
    assert_eq!(restored.rollback.as_deref(), Some("0.9999.1"));
    std::fs::write(&marker, "unknown").unwrap();
    assert!(restart().install_paused && !restart().can_resume);
    std::fs::remove_file(&marker).unwrap();
    assert!(!restart().install_paused);
    std::fs::create_dir(&marker).unwrap();
    assert!(restart().install_paused && !restart().can_resume);
}

#[test]
fn old_dashboard_tabs_see_why_install_is_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    std::fs::write(path.with_added_extension("rollback"), CURRENT).unwrap();
    let mut state = State::new(watch::channel(false).0, &path, false);
    state.latest = Some("0.9999.1".into());
    state.message = "Version 0.9999.1 available".into();
    let status = state.status();
    assert!(status["latest"].is_null());
    let message = status["message"].as_str().unwrap();
    let current = status["recovery_message"].as_str().unwrap();
    assert!(
        current.contains("paused") && !current.contains("Reload") && current.contains("0.9999.1")
    );
    assert!(
        message.contains("paused") && message.contains("Reload") && message.contains("0.9999.1")
    );
}

#[test]
fn schedule_survives_busy_check_and_suppresses_retry_after_rollback() {
    let now = Local::now();
    let schedule = crate::config::Schedule {
        enabled: true,
        time: now.format("%H:%M").to_string(),
        day: now.weekday().num_days_from_sunday(),
    };
    let mut pending = Pending::default();
    assert!(pending.take_due(&schedule, now, None, true).is_none());
    let deadline = pending.0.as_ref().unwrap().2;
    let (key, due) = pending
        .take_due(&schedule, now + chrono::Duration::minutes(2), None, false)
        .unwrap();
    assert_eq!(due, deadline);
    assert!(check_window(Some(Instant::now())).is_err());
    assert!(check_window(Some(due)).is_ok());
    assert!(check_window(None).is_ok());
    assert!(
        Pending::default()
            .take_due(&schedule, now, Some(&key), false)
            .is_none()
    );
    pending.take_due(&schedule, now, None, true);
    assert!(
        pending
            .take_due(&crate::config::Schedule::default(), now, None, false)
            .is_none()
    );
}

pub fn start(app: Shared) {
    if !SUPPORTED {
        return;
    }
    tokio::spawn(async move {
        let mut pending = Pending::default();
        let mut next = Instant::now();
        let attempts = app.lock().await.path.with_added_extension("last-update");
        let mut last = std::fs::read_to_string(&attempts).ok();
        loop {
            let now = Local::now();
            'schedule: {
                let mut server = app.lock().await;
                let window = pending.take_due(
                    &server.config.updates,
                    now,
                    last.as_deref(),
                    server.updates.busy,
                );
                let deadline = window.as_ref().map(|(_, end)| *end);
                if !server.updates.busy && (deadline.is_some() || next <= Instant::now()) {
                    if let Some((window, _)) = window {
                        last = Some(window.clone());
                        if crate::config::write(&attempts, &window).is_err() {
                            server.updates.message =
                                "Cannot record scheduled update attempt".into();
                            break 'schedule;
                        }
                    }
                    next = Instant::now() + Duration::from_secs(21600);
                    launch(app.clone(), &mut server, deadline.is_some(), deadline);
                }
            }
            tokio::time::sleep(Duration::from_secs(15)).await;
        }
    });
}

// The listener is bound, but do not accept edits or start another update
// until the helper knows this process can monitor and save a main UPS poll.
#[cfg(windows)]
pub async fn confirm_startup(app: &Shared, name: &str, deadline: Instant) -> Result<()> {
    use crate::Preflight;
    let mut ack = None;
    let mut next_retry = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        {
            let mut server = app.lock().await;
            let ready = {
                let live = server.live.lock().unwrap();
                if Instant::now() >= next_retry && live.retry_update_poll(&server.config) {
                    next_retry = Instant::now() + Duration::from_secs(3);
                }
                startup_ready(&live, &server.config, &mut ack)
            };
            if ready {
                let crate::Server {
                    path,
                    auth,
                    archive,
                    ..
                } = &mut *server;
                let archive = archive
                    .as_mut()
                    .context(Preflight("History writer unavailable"))?;
                ensure!(archive.update_recorded(), Preflight("Missing update gap"));
                auth.confirm_update(path, || {
                    ensure!(
                        Instant::now() < deadline,
                        Preflight("Update startup timed out")
                    );
                    crate::ready::Ready::signal(name)
                        .context(Preflight("Cannot signal update helper"))
                })?;
                // The signal can race the helper's timeout. Only the helper
                // knows whether it accepted this binary. Both generations
                // remove the marker on acceptance. Keep polling if it stays.
                let rollback = path.with_added_extension("rollback");
                drop(server);
                // Allow a busy helper time to clear a temporary lock.
                // Once the dashboard reports a pause, only the operator
                // can resume cleanup. Never prune silently behind that UI.
                for _ in 0..50 {
                    if !rollback.try_exists().unwrap_or(true) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                let mut server = app.lock().await;
                if rollback.try_exists().unwrap_or(true) {
                    crate::log::record(
                        server.path.parent().unwrap(),
                        "Update acceptance not confirmed. Installs and history cleanup paused.",
                    );
                    server.updates.install_paused = true;
                } else {
                    let crate::Server {
                        archive, config, ..
                    } = &mut *server;
                    // The listener has not started serving edits yet.
                    archive.as_mut().unwrap().resume_retention(config);
                    server.updates.accepted_at = Some(Instant::now());
                    server.updates.install_paused = false;
                    server.updates.can_resume = false;
                    crate::config::migrate_env(server.path.parent().unwrap());
                }
                server.updates.busy = false;
                return Ok(());
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    anyhow::bail!(Preflight(if ack.is_some() {
        "Timed out saving the UPS poll or update gap"
    } else {
        "Timed out waiting for UPS monitoring or history"
    }))
}

#[cfg(any(windows, test))]
fn startup_ready(
    live: &crate::Live,
    config: &crate::Config,
    ack: &mut Option<std::sync::mpsc::Receiver<bool>>,
) -> bool {
    use std::sync::mpsc::TryRecvError;
    if !live.service_ready(config) {
        *ack = None;
        return false;
    }
    if let Some(rx) = ack {
        match rx.try_recv() {
            Ok(true) => return true,
            Err(TryRecvError::Empty) => return false,
            _ => {}
        }
    }
    // This is nonblocking. Only the archive thread touches SQLite.
    *ack = live.history.checkpoint().ok().map(|(_, rx)| rx);
    false
}

#[test]
fn update_needs_a_persisted_poll_and_live_monitoring() {
    let mut config = crate::config::parse(
        include_str!("../config.example.yaml"),
        &crate::config::Secrets::test(),
    )
    .unwrap();
    let live = crate::Live::default();
    let mut ack = None;
    assert!(!startup_ready(&live, &config, &mut ack));
    let (tx, rx) = std::sync::mpsc::channel();
    ack = Some(rx);
    assert!(!startup_ready(&live, &config, &mut ack));
    tx.send(false).unwrap();
    assert!(!startup_ready(&live, &config, &mut ack));
    let (tx, rx) = std::sync::mpsc::channel();
    tx.send(true).unwrap();
    assert!(startup_ready(&live, &config, &mut Some(rx)));
    config.shutdown.dry_run = false;
    let (tx, rx) = std::sync::mpsc::channel();
    tx.send(true).unwrap();
    assert!(!startup_ready(&live, &config, &mut Some(rx)));
}

fn safe_to_restart(state: &crate::Live, config: &crate::Config) -> bool {
    !state.checking_feeds()
        && state.current(config).power == Power::Online
        && state.decision(config).action == Action::Idle
}

pub(crate) fn check_restart_power(state: &crate::Live, config: &crate::Config) -> Result<()> {
    ensure!(
        !state.checking_feeds(),
        "Update deferred. Try again after the backup power check finishes."
    );
    ensure!(
        safe_to_restart(state, config),
        "Update deferred. Try again on mains power with no pending power action."
    );
    ensure!(
        state.service_ready(config),
        "Update deferred. Check the UPS reading and secondary registration."
    );
    Ok(())
}

// The native window can retry while a poll is running, but approval
// is only for this configuration and one bounded wait.
#[cfg(any(test, all(windows, not(feature = "test-recorder"))))]
pub(crate) struct InstallWait {
    started: std::time::SystemTime,
    config: std::sync::Weak<crate::Config>,
}

#[cfg(any(test, all(windows, not(feature = "test-recorder"))))]
impl InstallWait {
    pub fn new(config: &std::sync::Arc<crate::Config>) -> Self {
        Self {
            started: std::time::SystemTime::now(),
            config: std::sync::Arc::downgrade(config),
        }
    }

    pub fn check_deadline(&self) -> Result<()> {
        ensure!(
            self.started
                .elapsed()
                .is_ok_and(|age| age < Duration::from_secs(6)),
            "Power check timed out. Try again."
        );
        Ok(())
    }

    pub fn validate(&self, config: &std::sync::Arc<crate::Config>) -> Result<()> {
        self.check_deadline()?;
        ensure!(
            self.config.ptr_eq(&std::sync::Arc::downgrade(config)),
            "Settings changed. Try again."
        );
        Ok(())
    }
}

#[test]
fn service_install_wait_expires_on_config_change_or_timeout() {
    let config = || {
        std::sync::Arc::new(
            crate::config::parse(
                include_str!("../config.example.yaml"),
                &crate::config::Secrets::test(),
            )
            .unwrap(),
        )
    };
    let original = config();
    let mut wait = InstallWait::new(&original);
    assert!(wait.validate(&original).is_ok());
    assert!(wait.validate(&config()).is_err());
    wait.started -= Duration::from_secs(7);
    assert!(wait.check_deadline().is_err());
    assert!(wait.validate(&original).is_err());
}

// An unconfigured dry-run monitor can move to the service before the first
// UPS connection. Never interrupt a known outage or a live power action.
#[cfg(any(test, all(windows, not(feature = "test-recorder"))))]
pub(crate) fn safe_to_install(state: &crate::Live, config: &crate::Config) -> bool {
    safe_to_restart(state, config)
        || (config.shutdown.dry_run
            && !state.checking_feeds()
            && state.current(config).power == Power::Unknown
            && state.decision(config).action == Action::Idle)
}

// A backup may take the full NUT timeout on every cycle. Wait outside
// both locks, then recheck power and configuration before committing.
// A configuration change can replace the poller, so bound the wait.
async fn wait_for_poll(app: &Shared) {
    let live = app.lock().await.live.clone();
    let _ = tokio::time::timeout(
        Duration::from_secs(6),
        crate::monitor::after_feeds(&live, |_, _| ()),
    )
    .await;
}

fn check_window(deadline: Option<Instant>) -> Result<()> {
    ensure!(
        deadline.is_none_or(|end| Instant::now() < end),
        "Scheduled update window expired"
    );
    Ok(())
}

fn launch(app: Shared, server: &mut crate::Server, install: bool, deadline: Option<Instant>) {
    let automatic = deadline.is_some();
    // Staging replaces wnc.previous.exe. Preserve the last known good
    // binary until recovery has been verified.
    let install = install && !server.updates.install_paused;
    server.updates.busy = true;
    // A scheduled check may find nothing to install.
    server.updates.installing = install && !automatic;
    server.updates.message = if server.updates.installing {
        "Preparing update…"
    } else {
        "Checking for updates…"
    }
    .into();
    let path = server.path.clone();
    let rejected = server.updates.rollback.clone().filter(|_| automatic);
    let schedule = server.config.updates.clone();
    let revision = server.revision();
    tokio::spawn(async move {
        let result = tokio::task::spawn_blocking(move || stage(install, rejected.as_deref())).await;
        if let Some(end) = deadline
            && matches!(&result, Ok(Ok((Some(_), Some(_)))))
        {
            {
                let mut server = app.lock().await;
                server.updates.installing = true;
                server.updates.message = "Preparing update…".into();
            }
            // Keep the verified candidate while power or registration recovers.
            // Bound retries so a weekly maintenance window cannot drift indefinitely.
            let mut delay = 15;
            while Instant::now() < end {
                wait_for_poll(&app).await;
                {
                    let mut server = app.lock().await;
                    if server.config.updates != schedule || server.revision() != revision {
                        break;
                    }
                    if check_restart_power(&server.live.lock().unwrap(), &server.config).is_ok() {
                        break;
                    }
                    server.updates.message =
                        "Waiting to update until mains power is available, no power action is pending and any required NUT registration is complete.".into();
                }
                tokio::time::sleep(
                    Duration::from_secs(delay).min(end.saturating_duration_since(Instant::now())),
                )
                .await;
                delay = (delay * 2).min(120);
            }
        }
        // Establish a waiting helper without holding either monitor lock.
        // If the final power or configuration check fails, closing its pipe
        // cancels the update and the original monitor stays in control.
        let prepared = async {
            let (version, staged) = result??;
            let helper = if let Some(staged) = staged {
                check_window(deadline)?;
                let candidate = version.clone().context("Missing version")?;
                Some(
                    tokio::task::spawn_blocking(move || {
                        prepare_helper(&path, staged, &candidate, deadline)
                    })
                    .await??,
                )
            } else {
                None
            };
            Ok::<_, anyhow::Error>((version, helper))
        }
        .await;
        if matches!(&prepared, Ok((_, Some(_)))) {
            wait_for_poll(&app).await;
        }
        let mut server = app.lock().await;
        let result: Result<String> = async {
            let (version, helper) = prepared?;
            let Some(version) = version else {
                server.updates.latest = None;
                return Ok("Up to date".into());
            };
            server.updates.latest = Some(version.clone());
            let Some(helper) = helper else {
                return Ok(format!("Version {version} available"));
            };
            ensure!(
                !automatic || server.config.updates == schedule,
                "Update schedule changed"
            );
            ensure!(revision == server.revision(), "Configuration changed");
            let live = server.live.clone();
            let config = server.config.clone();
            let path = server.path.clone();
            let raw = server.raw.clone();
            let secrets = server.secrets.clone();
            let identity = server.auth.identity()?;
            // Serialize configuration edits during the final check, but keep
            // the runtime and independent UPS poller free of disk operations.
            tokio::task::spawn_blocking(move || {
                helper.commit(&path, &raw, &secrets, &live, &config, &identity)
            })
            .await??;
            server.updates.restarting = true;
            server.updates.restart.send_replace(true);
            Ok("Restarting…".into())
        }
        .await;
        let message = result.unwrap_or_else(|e| {
            crate::log::record(server.path.parent().unwrap(), format_args!("Update: {e}"));
            format!("Update incomplete · {e}")
        });
        server.updates.message = message;
        server.updates.busy = server.updates.restarting;
        server.updates.installing = server.updates.restarting;
    });
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}
#[derive(Deserialize)]
struct Asset {
    name: String,
    digest: Option<String>,
}
fn stable_version(tag: &str) -> Result<Version> {
    let v = Version::parse(tag.strip_prefix('v').unwrap_or(tag))?;
    ensure!(
        v.major == 0 && v.pre.is_empty() && v.build.is_empty(),
        "Expected a stable 0.y.z release"
    );
    Ok(v)
}
fn newer(tag: &str) -> Result<Option<String>> {
    let v = stable_version(tag)?;
    Ok((v > Version::parse(CURRENT)?).then(|| v.to_string()))
}

// Each release is a complete replacement. GitHub's "latest" label and
// publication order can both disagree with the highest stable version.
fn newest_release(mut fetch: impl FnMut(usize) -> Result<(Vec<Release>, bool)>) -> Result<Release> {
    let mut best = None;
    let mut page = 1;
    loop {
        let (releases, more) = fetch(page)?;
        for release in releases {
            if !release.draft
                && !release.prerelease
                && let Ok(version) = stable_version(&release.tag_name)
                && best.as_ref().is_none_or(|(current, _)| version > *current)
            {
                best = Some((version, release));
            }
        }
        if !more {
            return best
                .map(|(_, release)| release)
                .context("No stable 0.y.z release available");
        }
        page += 1;
    }
}
// Hash while writing to a private temporary file. Windows opens it unshared,
// without an .exe name, and deletes it on close even if this process dies.
fn download(mut body: impl Read, asset: &Asset, dir: &Path) -> Result<std::fs::File> {
    let mut file = tempfile::tempfile_in(dir)?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 16384];
    loop {
        let n = match body.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        hash.update(&buffer[..n]);
        file.write_all(&buffer[..n])?;
    }
    let sha: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    ensure!(
        asset.digest.as_deref() == Some(&format!("sha256:{sha}")),
        "Release checksum mismatch"
    );
    file.rewind()?;
    Ok(file)
}
#[cfg(test)]
fn verify(bytes: &[u8], asset: &Asset) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let result = download(bytes, asset, dir.path()).map(|mut file| {
        let mut saved = Vec::new();
        file.read_to_end(&mut saved).unwrap();
        assert_eq!(saved, bytes);
    });
    assert_eq!(std::fs::read_dir(&dir)?.count(), 0);
    result
}
fn stage(
    install: bool,
    rejected: Option<&str>,
) -> Result<(Option<String>, Option<tempfile::TempPath>)> {
    ensure!(SUPPORTED, "Updates require a production Windows x64 build");
    let agent = ureq::Agent::config_builder()
        .https_only(true)
        .timeout_global(Some(Duration::from_secs(120)))
        // A TLS connection allocates both buffers twice, 128 KiB each by default.
        // Keep room for the largest response header ureq accepts (64 KiB).
        .input_buffer_size(65536)
        .output_buffer_size(16384)
        .build()
        .new_agent();
    let release = newest_release(|page| {
        let mut response = agent
            .get(format!(
                "https://api.github.com/repos/{REPO}/releases?per_page=100&page={page}"
            ))
            .header("User-Agent", "Windows-NUT-Client")
            .call()?;
        // Keep all requests on the fixed repository URL, even across pages.
        let more = response
            .headers()
            .get_all("link")
            .iter()
            .any(|h| h.to_str().is_ok_and(|links| links.contains("rel=\"next\"")));
        Ok((response.body_mut().read_json()?, more))
    })?;
    let version = newer(&release.tag_name)?;
    if !install || version.is_none() || version.as_deref() == rejected {
        return Ok((version, None));
    }
    let asset = release
        .assets
        .iter()
        .find(|a| a.name == "wnc.exe")
        .context("Missing wnc.exe")?;
    let exe = std::env::current_exe()?;
    ensure!(
        exe.file_name() == Some("wnc.exe".as_ref()),
        "Run as wnc.exe to update"
    );
    let body = agent
        .get(format!(
            "https://github.com/{REPO}/releases/download/{}/wnc.exe",
            release.tag_name
        ))
        .call()?
        .into_body()
        .into_with_config()
        .limit(100_000_000)
        .reader();
    let mut verified = download(body, asset, exe.parent().unwrap())?;
    let mut file = tempfile::Builder::new()
        .suffix(".exe")
        .tempfile_in(exe.parent().unwrap())?;
    std::io::copy(&mut verified, &mut file)?;
    drop(verified); // Release the download before allocating the rollback copy.
    file.as_file().sync_all()?;
    let staged = file.into_temp_path();
    #[cfg(windows)]
    if <crate::Args as clap::Parser>::parse().service {
        // Preflight recovery while the old monitor is still polling.
        let _ = service_handle()?;
        service_processes().context("Cannot verify service manager for rollback")?;
    }
    // Copy the recovery executable while polling is still independent of installation.
    let backup = tempfile::NamedTempFile::new_in(exe.parent().unwrap())?.into_temp_path();
    std::fs::copy(&exe, &backup)?;
    std::fs::File::options()
        .write(true)
        .open(&backup)?
        .sync_all()?;
    backup.persist(exe.with_file_name("wnc.previous.exe"))?;
    Ok((version, Some(staged)))
}

#[cfg(windows)]
fn validate_candidate(staged: &Path, path: &Path, port: Option<u16>) -> Result<()> {
    let mut cmd = validation_command(staged, path, port);
    let mut child = cmd.spawn()?;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(status) = child.try_wait()? {
            ensure!(
                status.success(),
                "New release failed validation. Check settings, credentials, hooks and history storage"
            );
            break;
        }
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            anyhow::bail!("Configuration check timed out")
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

#[cfg(any(windows, test))]
fn update_command(exe: &Path) -> std::process::Command {
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(exe);
    // FreeConsole leaves invalid inherited standard handles on desktop launches.
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x08000000);
    cmd
}

#[cfg(any(windows, test))]
fn validation_command(exe: &Path, path: &Path, port: Option<u16>) -> std::process::Command {
    let mut cmd = update_command(exe);
    cmd.arg("--check").arg("--config").arg(path);
    if let Some(port) = port {
        cmd.arg("--port").arg(port.to_string());
    }
    cmd
}

#[cfg(all(windows, test))]
#[test]
fn updater_can_launch_after_console_detach() {
    use std::process::{Command, Stdio};
    let exe = std::env::current_exe().unwrap();
    // Isolate the detach from the test runner and its other tests.
    const DETACHED_OK: i32 = 42;
    if std::env::var_os("WNC_TEST_DETACH").is_none() {
        // The harness exits zero if a renamed filter matches no tests.
        assert_eq!(
            Command::new(exe)
                .args([
                    "--exact",
                    "updates::updater_can_launch_after_console_detach"
                ])
                .env("WNC_TEST_DETACH", "1")
                .status()
                .unwrap()
                .code(),
            Some(DETACHED_OK)
        );
        return;
    }
    use windows_sys::Win32::System::Console::{
        FreeConsole, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
    };
    // SAFETY: this dedicated process owns its console handles. Emulate stale
    // handles even on CI runners where stdout and stderr were redirected.
    unsafe {
        FreeConsole();
        for slot in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            assert_ne!(SetStdHandle(slot, 0x1234usize as _), 0);
        }
    }
    assert!(
        update_command(&exe)
            .arg("--list")
            .status()
            .unwrap()
            .success()
    );
    let mut helper = update_command(&exe)
        .stdin(Stdio::piped())
        .arg("--list")
        .spawn()
        .unwrap();
    assert!(helper.stdin.is_some());
    assert!(helper.wait().unwrap().success());
    // Do not let the test harness print to the invalid handles.
    std::process::exit(DETACHED_OK);
}

#[test]
fn staged_validation_preserves_port_override() {
    for port in [Some(8081), Some(0), None] {
        let cmd = validation_command(Path::new("staged.exe"), Path::new("test.yaml"), port);
        let args = cmd.get_args().collect::<Vec<_>>();
        assert_eq!(args.get(3).is_some(), port.is_some());
        if let Some(n) = port {
            assert_eq!(args[3], "--port");
            assert_eq!(args[4].to_string_lossy(), n.to_string());
        }
    }
}

fn begin_gap(marker: &Path, start: i64) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(marker.parent().unwrap())?;
    write!(file, "{start}")?;
    file.as_file().sync_all()?;
    file.persist_noclobber(marker).context("Cannot start update. Check that the previous gap was saved to history and the configuration directory is writable")?;
    Ok(())
}

#[test]
fn cannot_overwrite_an_uncommitted_gap() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("test.yaml.update");
    begin_gap(&marker, 123).unwrap();
    assert!(begin_gap(&marker, 456).is_err());
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "123");
}

fn verify_inputs(
    path: &Path,
    raw: &str,
    secrets: &crate::config::Secrets,
    identity: &crate::auth::Identity,
) -> Result<()> {
    let dir = path.parent().context("Missing configuration directory")?;
    ensure!(crate::config::read(path)? == raw, "Configuration changed");
    let fresh = crate::config::Secrets::load(dir)?;
    ensure!(
        fresh.same_runtime_settings(secrets),
        "Environment changed. Check .env and restart before installing."
    );
    let mut config = crate::config::parse(raw, &fresh)?;
    crate::credentials::load(path, &mut config)?;
    identity.verify(path)?;
    crate::history::check(path)?;
    crate::hooks::Hooks::load(dir)?;
    Ok(())
}

#[test]
fn changed_environment_cancels_the_update() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.yaml");
    // The monitor always keeps a normalized copy of YAML read from disk.
    // Exercise Windows line endings even on a Unix checkout.
    let example = crate::config::normalize(include_str!("../config.example.yaml"));
    std::fs::write(&path, example.replace('\n', "\r\n")).unwrap();
    let raw = crate::config::read(&path).unwrap();
    assert_eq!(raw, example);
    let env = dir.path().join(".env");
    let token = "a".repeat(64);
    std::fs::write(&env, format!("WNC_ADMIN_TOKEN={token}\nWNC_HOST=127.0.0.1")).unwrap();
    let secrets = crate::config::Secrets::load(dir.path()).unwrap();
    let identity = crate::auth::Auth::load(&path, "", false)
        .identity()
        .unwrap();
    verify_inputs(&path, &raw, &secrets, &identity).unwrap();
    std::fs::write(&env, "WNC_HOST=127.0.0.1").unwrap();
    verify_inputs(&path, &raw, &secrets, &identity).unwrap();
    std::fs::write(
        &env,
        format!("WNC_ADMIN_TOKEN={token}\nWNC_HOST=invalid\nEXTRA=changed"),
    )
    .unwrap();
    assert!(verify_inputs(&path, &raw, &secrets, &identity).is_err());
}

fn cancel_gap(marker: &Path) {
    if let Err(error) = std::fs::remove_file(marker)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log::record(
            marker.parent().unwrap(),
            format_args!(
                "Update cancelled. Could not remove the gap marker {}: {error}",
                marker.display()
            ),
        );
    }
}

// An interrupted service installation can leave a Manual service registered.
// Neither a new desktop binary nor a rollback could start in that state.
#[cfg(any(test, all(windows, not(feature = "test-recorder"))))]
fn check_restart_target(service: bool, installed: impl FnOnce() -> Result<bool>) -> Result<()> {
    ensure!(
        service || !installed()?,
        "Update deferred. Resolve the WindowsNUTMonitor installation before restarting the desktop."
    );
    Ok(())
}

#[test]
fn interrupted_install_blocks_desktop_updates_only() {
    assert!(check_restart_target(false, || Ok(true)).is_err());
    assert!(check_restart_target(false, || Ok(false)).is_ok());
    assert!(check_restart_target(true, || panic!("service updating itself")).is_ok());
}

struct Prepared {
    deadline: Option<Instant>,
    #[cfg(all(windows, not(feature = "test-recorder")))]
    service: bool,
    child: std::process::Child,
    staged: tempfile::TempPath,
}

impl Prepared {
    fn commit(
        mut self,
        path: &Path,
        raw: &str,
        secrets: &crate::config::Secrets,
        live: &std::sync::Mutex<crate::Live>,
        config: &crate::Config,
        identity: &crate::auth::Identity,
    ) -> Result<()> {
        let (sequence, ack) = {
            let state = live.lock().unwrap();
            check_restart_power(&state, config)?;
            state.history.checkpoint()?
        };
        ensure!(
            ack.recv_timeout(Duration::from_secs(3)).unwrap_or(false),
            "Update deferred. Waiting for history to be saved."
        );
        ensure!(self.child.try_wait()?.is_none(), "Update helper stopped");
        #[cfg(all(windows, not(feature = "test-recorder")))]
        check_restart_target(self.service, || Ok(crate::service::installed()?))?;
        let marker = path.with_added_extension("update");
        let start = chrono::Utc::now().timestamp_millis();
        begin_gap(&marker, start)?;
        let staged = self.staged.keep().inspect_err(|_| {
            cancel_gap(&marker);
        })?;
        let send: Result<()> = (|| {
            // A weekly install can have waited for mains power for an hour.
            // Re-read both .env locations and all startup files after staging.
            verify_inputs(path, raw, secrets, identity).context("Startup settings changed or unavailable. Check configuration, dashboard and UPS credentials, .env and hooks before updating.")?;
            let mut pipe = self.child.stdin.take().context("Missing helper pipe")?;
            let mut state = live.lock().unwrap();
            check_restart_power(&state, config)?;
            ensure!(
                state.history.unchanged_since(sequence) && !state.history.recorded_after(start),
                "A newer reading arrived during handoff. Retry the update."
            );
            check_window(self.deadline)?;
            pipe.write_all(&start.to_le_bytes())?;
            state.history.stop_recording();
            Ok(())
        })();
        if let Err(e) = send {
            cancel_gap(&marker);
            let _ = std::fs::remove_file(staged);
            return Err(e);
        }
        Ok(())
    }
}

#[cfg(not(windows))]
fn prepare_helper(
    _: &Path,
    _: tempfile::TempPath,
    _: &str,
    _: Option<Instant>,
) -> Result<Prepared> {
    anyhow::bail!("Updates require Windows")
}

#[cfg(windows)]
fn prepare_helper(
    path: &Path,
    staged: tempfile::TempPath,
    version: &str,
    deadline: Option<Instant>,
) -> Result<Prepared> {
    use std::process::Stdio;
    let previous = std::env::current_exe()?.with_file_name("wnc.previous.exe");
    let ready = crate::ready::Ready::create()?;
    let mut cmd = update_command(&previous);
    let args = <crate::Args as clap::Parser>::parse();
    cmd.stdin(Stdio::piped())
        .env("WNC_HELPER_READY", &ready.name)
        .env("WNC_HELPER_PARENT", std::process::id().to_string())
        .arg("--finish-update")
        .arg(&staged)
        .arg("--config")
        .arg(path)
        .env("WNC_CANDIDATE_VERSION", version);
    if args.no_window {
        cmd.arg("--no-window");
    }
    if args.service {
        cmd.arg("--service");
    }
    if let Some(port) = args.port {
        cmd.arg("--port").arg(port.to_string());
    }
    let mut child = cmd.spawn()?;
    for _ in 0..200 {
        ensure!(
            child.try_wait()?.is_none(),
            "Update helper exited before handoff"
        );
        if ready.signalled() {
            validate_candidate(&staged, path, args.port)?;
            return Ok(Prepared {
                deadline,
                #[cfg(not(feature = "test-recorder"))]
                service: args.service,
                child,
                staged,
            });
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // Closing the commit pipe lets a late helper restore its reservation.
    drop(child.stdin.take());
    for _ in 0..20 {
        if child.try_wait()?.is_some() {
            anyhow::bail!("Update helper failed to acknowledge startup");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    anyhow::bail!("Update helper failed to acknowledge startup")
}

// A readable marker can still be locked against replacement. Save the
// candidate before signalling readiness, while the original is monitoring.
#[cfg(any(test, windows))]
fn reserve_rollback(
    path: &Path,
    version: &str,
    replace: impl FnOnce() -> Result<Option<String>>,
) -> Result<Option<String>> {
    let previous = match std::fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).context("Cannot read rollback marker"),
    };
    crate::config::write(path, version).context("Cannot save rollback marker")?;
    let result = replace();
    // Only an installed candidate can be rejected. Cancellation and a
    // failed executable rename must both leave the prior decision intact.
    if !matches!(result, Ok(Some(_))) {
        let restored = match previous {
            Some(bytes) => crate::config::write_bytes(path, &bytes),
            None => std::fs::remove_file(path).map_err(Into::into),
        };
        if restored.is_err() {
            crate::log::update(
                path.parent().unwrap(),
                "Cannot restore the prior rollback marker. Check the last update before retrying.",
            );
        }
    }
    result
}

#[test]
fn reserve_recovery_before_accepting_handoff() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.rollback");
    let reserve = |ok: bool| {
        reserve_rollback(&path, "0.2.3", || {
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "0.2.3");
            ensure!(ok, "cancelled");
            Ok(Some("start".into()))
        })
    };
    assert!(reserve(false).is_err());
    assert!(!path.exists());
    std::fs::write(&path, "0.2.2").unwrap();
    assert!(reserve(false).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "0.2.2");
    assert!(
        reserve_rollback(&path, "0.2.3", || Ok(None))
            .unwrap()
            .is_none()
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "0.2.2");
    reserve(true).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "0.2.3");
    assert!(clear_rollback(&path, "0.2.2").is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "0.2.3");
    clear_rollback(&path, "0.2.3").unwrap();
    clear_rollback(&path, "0.2.3").unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(clear_rollback(&path, "0.2.3").is_err());
    assert!(reserve_rollback(&path, "0.2.4", || panic!("handed off without a marker")).is_err());
}

// Open the parent before acknowledging readiness. An open process handle
// stays valid across PID reuse and requires no filesystem access after commit.
#[cfg(windows)]
fn await_commit(ready: &str) -> Result<String> {
    use std::{
        io::Read,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    };
    use windows_sys::Win32::{Foundation::WAIT_OBJECT_0, System::Threading::*};
    let pid = std::env::var("WNC_HELPER_PARENT")?.parse()?;
    // SAFETY: request synchronization only, then own the handle exactly once.
    let raw = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    ensure!(!raw.is_null(), "Cannot wait for update parent");
    let parent = unsafe { OwnedHandle::from_raw_handle(raw) };
    crate::ready::Ready::signal(ready)?;
    let mut start = [0u8; 8];
    std::io::stdin()
        .read_exact(&mut start)
        .context("Update cancelled")?;
    // SAFETY: the parent handle remains alive until this wait completes.
    ensure!(
        unsafe { WaitForSingleObject(parent.as_raw_handle(), INFINITE) } == WAIT_OBJECT_0,
        "Cannot confirm monitor exit"
    );
    Ok(i64::from_le_bytes(start).to_string())
}

#[cfg(windows)]
pub fn finish(args: &crate::Args, staged: &Path) -> Result<()> {
    use crate::ready::Restart;
    use std::{fs, thread::sleep};
    let previous = std::env::current_exe()?;
    ensure!(
        previous.file_name() == Some("wnc.previous.exe".as_ref())
            && staged.parent() == previous.parent(),
        "Invalid update paths"
    );
    let exe = previous.with_file_name("wnc.exe");
    let path = args
        .config
        .clone()
        .unwrap_or_else(|| exe.with_file_name("config.yaml"));
    let marker = path.with_added_extension("update");
    let rollback = path.with_added_extension("rollback");
    let dir = path.parent().unwrap();
    let lock = fs::File::open(path.with_added_extension("lock"))?;
    let version = std::env::var("WNC_CANDIDATE_VERSION").unwrap_or_else(|_| "unknown".into());
    let ready = std::env::var("WNC_HELPER_READY").ok();
    if ready.is_none() {
        // Direct recovery invocations have no live parent.
        lock.lock_shared()?;
    }
    let handoff = reserve_rollback(&rollback, &version, || {
        let start = match &ready {
            Some(event) => await_commit(event)?,
            None => fs::read_to_string(&marker)
                .unwrap_or_else(|_| chrono::Utc::now().timestamp_millis().to_string()),
        };
        // Windows releases the image a little after the configuration lock.
        for _ in 0..100 {
            if fs::rename(staged, &exe).is_ok() {
                return Ok(Some(start));
            }
            sleep(Duration::from_millis(50));
        }
        Ok(None)
    });
    drop(lock);
    let started = match handoff {
        Ok(started) => started,
        Err(error) if ready.is_some() => return Err(error),
        Err(_) => {
            crate::log::update(dir, "Cannot save rollback marker. Skipping installation.");
            None
        }
    };
    if started.is_none() {
        let _ = fs::remove_file(staged);
        crate::log::update(
            dir,
            "Cannot replace executable. Restarting original monitor.",
        );
    }
    let launch = |mode: Restart| -> Result<bool> {
        let candidate = matches!(mode, Restart::Candidate);
        let event = crate::ready::Ready::for_restart(mode)?;
        if args.service {
            return restart_service(&event, &exe, candidate);
        }
        let mut child = match update_command(&exe)
            .env_remove("WNC_HELPER_READY")
            .env_remove("WNC_HELPER_PARENT")
            .arg("--ready-event")
            .arg(&event.name)
            .args(std::env::args_os().skip(3))
            .spawn()
        {
            Ok(child) => child,
            Err(_) => return Ok(false),
        };
        for _ in 0..150 {
            if event.signalled() {
                return Ok(true);
            }
            if matches!(child.try_wait(), Ok(Some(_))) {
                return Ok(false);
            }
            sleep(Duration::from_millis(100));
        }
        if event.signalled() {
            return Ok(true);
        }
        ensure!(
            candidate,
            "Original monitor is slow to become ready. Leaving it running."
        );
        if let Err(e) = child.kill()
            && child.try_wait()?.is_none()
        {
            return Err(e.into());
        }
        child.wait()?;
        Ok(false)
    };
    // Report only after handoff. Log before the blocking desktop dialog,
    // and never start a second monitor when process status is uncertain.
    let report_failure = |error: &anyhow::Error| {
        crate::log::update(
            dir,
            &format!("Cannot confirm monitoring after update: {error}"),
        );
        #[cfg(not(feature = "test-recorder"))]
        if !args.service && !args.no_window && crate::desktop::interactive() {
            crate::desktop::recovery_failure();
        }
    };
    let retry_restore = |mode| -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(10);
        // Only retry a confirmed failure to start. A slow original binary
        // must keep running, even if its readiness event never arrives.
        while !launch(mode)? {
            ensure!(
                Instant::now() < deadline,
                "Original monitor failed to start"
            );
            sleep(Duration::from_millis(500));
        }
        Ok(())
    };
    let restore = |mode| retry_restore(mode).inspect_err(report_failure);
    let Some(started) = started else {
        return restore(Restart::Restore);
    };
    let ready = match launch(Restart::Candidate) {
        Ok(ready) => ready,
        // A transient SCM error can occur before the candidate even starts.
        // Retry the status check before touching the installed image.
        Err(e)
            if args.service
                && retry_discovery(
                    || Ok(service_handle()?.query_status()?),
                    || sleep(Duration::from_millis(100)),
                )
                .is_ok_and(|s| {
                    s.current_state == windows_service::service::ServiceState::Stopped
                }) =>
        {
            crate::log::update(dir, &format!("Service launch failed: {e}"));
            false
        }
        Err(e) => {
            report_failure(&e);
            return Err(e);
        }
    };
    if !ready {
        crate::log::update(dir, "Candidate did not start. Restoring previous monitor.");
        let deadline = Instant::now() + Duration::from_secs(15);
        let restored = loop {
            match fs::rename(&previous, &exe) {
                Ok(()) => break Ok(()),
                Err(e) if Instant::now() >= deadline => break Err(e),
                Err(_) => sleep(Duration::from_millis(100)),
            }
        };
        let _ = crate::config::write(&marker, &started);
        if let Err(e) = restored {
            // A controlled rejection suppresses SCM failure actions. If
            // Windows blocks rollback, try to resume the installed image.
            crate::log::update(
                dir,
                "Rollback blocked. Trying the installed monitor. Check the running version and restore the backup manually.",
            );
            restore(Restart::Blocked).context("Cannot restart after blocked rollback")?;
            return Err(e.into());
        }
        restore(Restart::Restore).context("Rollback failed")?;
    } else {
        use windows_sys::Win32::Foundation::{
            ERROR_ACCESS_DENIED, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION,
        };
        // Leave time for the candidate to observe acceptance.
        let deadline = Instant::now() + Duration::from_secs(1);
        while let Err(error) = clear_rollback(&rollback, &version) {
            let locked = matches!(
                error.raw_os_error().map(|code| code as u32),
                Some(ERROR_ACCESS_DENIED | ERROR_LOCK_VIOLATION | ERROR_SHARING_VIOLATION)
            );
            if !locked || Instant::now() >= deadline {
                crate::log::update(
                    dir,
                    "Update accepted, but the rollback marker could not be cleared. Check OPERATIONS.md before restarting.",
                );
                break;
            }
            sleep(Duration::from_millis(100));
        }
    }
    Ok(())
}

#[test]
fn skips_intermediate_releases_and_keeps_the_winning_asset() {
    let release = |tag: &str| Release {
        tag_name: tag.into(),
        draft: false,
        prerelease: false,
        assets: vec![Asset {
            name: "wnc.exe".into(),
            digest: Some(tag.into()),
        }],
    };
    let selected = newest_release(|page| match page {
        1 => Ok((
            vec![
                release("v0.9999.9"),
                release("v0.9999.8"),
                Release {
                    draft: true,
                    ..release("v0.9999.12")
                },
            ],
            true,
        )),
        2 => Ok((
            vec![
                release("invalid"),
                release("v0.9999.10"),
                release("v0.9999.11-rc.1"),
                Release {
                    prerelease: true,
                    ..release("v0.9999.11")
                },
                release("v1.0.0"),
                release("v0.9998.99"),
            ],
            false,
        )),
        _ => unreachable!(),
    })
    .unwrap();
    assert_eq!(
        newer(&selected.tag_name).unwrap().as_deref(),
        Some("0.9999.10")
    );
    assert_eq!(selected.assets[0].digest.as_deref(), Some("v0.9999.10"));
    assert!(newest_release(|_| Ok((vec![release("v1.0.0")], false))).is_err());
    assert!(
        newest_release(|page| {
            ensure!(page == 1, "Incomplete release list");
            Ok((vec![release("v0.9999.9")], true))
        })
        .is_err()
    );
}

#[test]
fn versions_and_integrity() {
    assert!(newer(CURRENT).unwrap().is_none());
    assert!(newer("v0.9999.1").unwrap().is_some());
    assert!(newer("v0.2.1-beta").is_err());
    let asset = Asset {
        name: "wnc.exe".into(),
        digest: Some(
            "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
        ),
    };
    // A short read followed by an interrupted read must preserve the digest.
    struct Interrupted(bool);
    impl Read for Interrupted {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            if std::mem::take(&mut self.0) {
                return Err(std::io::ErrorKind::Interrupted.into());
            }
            Ok(0)
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let chunks = (&b"a"[..]).chain(Interrupted(true)).chain(&b"bc"[..]);
    let mut file = download(chunks, &asset, dir.path()).unwrap();
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, b"abc");
    verify(b"abc", &asset).unwrap();
    assert!(verify(b"abd", &asset).is_err());
}
#[cfg(windows)]
fn service_handle() -> Result<windows_service::service::Service> {
    use windows_service::{
        service::ServiceAccess,
        service_manager::{ServiceManager, ServiceManagerAccess},
    };
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
    let service = manager.open_service(
        crate::service::NAME,
        ServiceAccess::QUERY_STATUS | ServiceAccess::START | ServiceAccess::STOP,
    )?;
    Ok(service)
}

#[cfg(windows)]
fn restart_service(event: &crate::ready::Ready, exe: &Path, installing: bool) -> Result<bool> {
    use windows_service::service::ServiceState;
    let pause = || std::thread::sleep(Duration::from_millis(100));
    let service = if installing {
        service_handle()?
    } else {
        retry_discovery(service_handle, pause)?
    };
    // The parent releases its configuration lock just before reporting Stopped.
    let stopped = || -> Result<()> {
        for _ in 0..150 {
            if service
                .query_status()
                .is_ok_and(|s| s.current_state == ServiceState::Stopped)
            {
                return Ok(());
            }
            pause();
        }
        anyhow::bail!("Service is still running. Refusing to replace it.")
    };
    stopped()?;
    let before = match service_processes() {
        Ok(processes) => Some(processes),
        // Decline the candidate and restore the previous monitor. A snapshot
        // failure must never prevent starting that known-good binary.
        Err(_) if installing => return Ok(false),
        Err(_) => None,
    };
    let mut candidate = None;
    let started = service.start(&[&event.name]).is_ok();
    if started {
        for _ in 0..300 {
            if event.signalled() {
                return Ok(true);
            }
            if let Ok(status) = service.query_status() {
                if status.current_state == ServiceState::Stopped {
                    return Ok(false);
                }
                if candidate.is_none() && status.current_state == ServiceState::Running {
                    candidate = verified_candidate(&service, exe).ok();
                }
            }
            pause();
        }
    }
    if event.signalled() {
        return Ok(true);
    }
    if !service
        .query_status()
        .is_ok_and(|s| s.current_state == ServiceState::Stopped)
    {
        ensure!(
            installing,
            "Original service is slow to become ready. Leaving it running."
        );
        ensure!(started, "Service was started by a different process");
        let _ = service.stop();
        if stopped().is_err() {
            let process = match candidate {
                Some(handle) => handle,
                None => {
                    let found = retry_discovery(
                        || {
                            let status = service.query_status()?;
                            if status.current_state == ServiceState::Stopped {
                                return Ok(None);
                            }
                            if matches!(
                                status.current_state,
                                ServiceState::StartPending | ServiceState::StopPending
                            ) && status.service_type
                                == windows_service::service::ServiceType::OWN_PROCESS
                            {
                                pending_candidate(
                                    exe,
                                    before
                                        .as_deref()
                                        .context("Missing pre-launch process snapshot")?,
                                )
                                .map(Some)
                            } else {
                                verified_candidate(&service, exe).map(Some)
                            }
                        },
                        pause,
                    )?;
                    let Some(handle) = found else {
                        return Ok(false);
                    };
                    handle
                }
            };
            stop_unresponsive_candidate(process)?;
            stopped()?;
        }
    }
    Ok(false)
}

// Retry the complete identity check on transient SCM or snapshot errors.
// Never relax process verification, even when recovery times out.
#[cfg(any(test, windows))]
fn retry_discovery<T>(mut discover: impl FnMut() -> Result<T>, pause: impl Fn()) -> Result<T> {
    for _ in 0..50 {
        if let Ok(found) = discover() {
            return Ok(found);
        }
        pause();
    }
    discover()
}

#[test]
fn process_discovery_retries_but_never_accepts_an_error() {
    let mut calls = 0;
    let found = retry_discovery(
        || {
            calls += 1;
            ensure!(calls >= 3, "snapshot unavailable");
            Ok(42)
        },
        || {},
    )
    .unwrap();
    assert_eq!((found, calls), (42, 3));
    let mut failed = 0;
    let result: Result<()> = retry_discovery(
        || {
            failed += 1;
            anyhow::bail!("ambiguous processes")
        },
        || {},
    );
    assert!(result.is_err());
    assert_eq!(failed, 51);
}

// The SCM may have no valid PID during StartPending or StopPending.
// Compare its child processes before and after our StartService call.
// Only accept a single new session-zero instance of this installed image.
#[cfg(windows)]
fn service_processes() -> Result<Vec<u32>> {
    use std::os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    };
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        System::{Diagnostics::ToolHelp::*, SystemInformation::GetSystemDirectoryW},
    };
    let mut system = vec![0u16; 32768];
    // SAFETY: the buffer is writable for the supplied number of wide characters.
    let len = unsafe { GetSystemDirectoryW(system.as_mut_ptr(), system.len() as u32) } as usize;
    ensure!(
        len > 0 && len < system.len(),
        "Cannot resolve system directory"
    );
    let scm = std::path::PathBuf::from(std::ffi::OsString::from_wide(&system[..len]))
        .join("services.exe")
        .canonicalize()?;
    // SAFETY: no process-specific data is requested. Own the returned snapshot once.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    ensure!(
        snapshot != INVALID_HANDLE_VALUE,
        "Cannot snapshot processes"
    );
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut parent = None;
    let mut children = Vec::new();
    // SAFETY: the snapshot stays open and entry is initialized with its size.
    let mut ok = unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) };
    while ok != 0 {
        let end = entry
            .szExeFile
            .iter()
            .position(|c| *c == 0)
            .unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
        if name.eq_ignore_ascii_case("services.exe")
            && open_image(entry.th32ProcessID, &scm, false).is_ok()
        {
            ensure!(parent.is_none(), "Ambiguous service manager");
            parent = Some(entry.th32ProcessID);
        }
        if name.eq_ignore_ascii_case("wnc.exe") {
            children.push((entry.th32ProcessID, entry.th32ParentProcessID));
        }
        // SAFETY: same open snapshot and entry as above.
        ok = unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) };
    }
    ensure!(
        std::io::Error::last_os_error().raw_os_error()
            == Some(windows_sys::Win32::Foundation::ERROR_NO_MORE_FILES as i32),
        "Incomplete process snapshot"
    );
    let parent = parent.context("Cannot identify service manager")?;
    Ok(children
        .into_iter()
        .filter_map(|(pid, p)| (p == parent).then_some(pid))
        .collect())
}

#[cfg(windows)]
fn pending_candidate(exe: &Path, before: &[u32]) -> Result<std::os::windows::io::OwnedHandle> {
    let mut candidates = service_processes()?
        .into_iter()
        .filter(|pid| !before.contains(pid))
        .filter_map(|pid| open_image(pid, exe, true).ok().map(|handle| (pid, handle)));
    let (pid, handle) = candidates
        .next()
        .context("No matching new service process")?;
    ensure!(
        candidates.next().is_none() && service_processes()?.contains(&pid),
        "Service process changed or ambiguous"
    );
    Ok(handle)
}

#[cfg(windows)]
fn verified_candidate(
    service: &windows_service::service::Service,
    exe: &Path,
) -> Result<std::os::windows::io::OwnedHandle> {
    let status = service.query_status()?;
    ensure!(
        status.service_type == windows_service::service::ServiceType::OWN_PROCESS,
        "Expected a dedicated WNC service"
    );
    let pid = status.process_id.context("No running WNC service")?;
    let handle = open_image(pid, exe, true)?;
    ensure!(
        service.query_status()?.process_id == Some(pid),
        "Service process changed"
    );
    Ok(handle)
}

#[cfg(windows)]
fn open_image(pid: u32, exe: &Path, terminate: bool) -> Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    };
    use windows_sys::Win32::System::{RemoteDesktop::ProcessIdToSessionId, Threading::*};
    // SAFETY: hold a kernel handle so PID reuse cannot redirect termination.
    let process = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION
                | if terminate {
                    PROCESS_TERMINATE | PROCESS_SYNCHRONIZE
                } else {
                    0
                },
            0,
            pid,
        )
    };
    ensure!(
        !process.is_null(),
        "Cannot open unresponsive service process"
    );
    // SAFETY: OpenProcess succeeded and we take ownership exactly once.
    let process = unsafe { OwnedHandle::from_raw_handle(process) };
    let mut path = vec![0u16; 32768];
    let mut size = path.len() as u32;
    // SAFETY: size is the writable capacity of path in UTF-16 code units.
    ensure!(
        unsafe {
            QueryFullProcessImageNameW(
                process.as_raw_handle(),
                PROCESS_NAME_WIN32,
                path.as_mut_ptr(),
                &mut size,
            )
        } != 0,
        "Cannot verify service executable"
    );
    let running = std::path::PathBuf::from(std::ffi::OsString::from_wide(&path[..size as usize]));
    let mut session = 0;
    // SAFETY: session points to a writable DWORD.
    ensure!(
        unsafe { ProcessIdToSessionId(pid, &mut session) } != 0
            && session == 0
            && running.canonicalize()? == exe.canonicalize()?,
        "Service process changed during update"
    );
    Ok(process)
}

#[cfg(windows)]
fn stop_unresponsive_candidate(process: std::os::windows::io::OwnedHandle) -> Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::{Foundation::WAIT_OBJECT_0, System::Threading::*};
    // SAFETY: handle is still owned and identifies the verified WNC candidate.
    unsafe {
        if WaitForSingleObject(process.as_raw_handle(), 0) == WAIT_OBJECT_0 {
            return Ok(());
        }
        ensure!(
            TerminateProcess(process.as_raw_handle(), 1) != 0,
            "Cannot stop unresponsive candidate"
        );
        ensure!(
            WaitForSingleObject(process.as_raw_handle(), 5000) == WAIT_OBJECT_0,
            "Service process is still terminating"
        );
    }
    Ok(())
}
