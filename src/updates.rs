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
    io::Write,
    path::Path,
    time::{Duration, Instant},
};
use tokio::sync::watch;

const CURRENT: &str = match option_env!("WNC_VERSION") {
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
    busy: bool,
    pub restarting: bool,
    message: String,
    #[serde(skip)]
    restart: watch::Sender<bool>,
}
impl State {
    pub fn new(restart: watch::Sender<bool>, path: &Path) -> Self {
        Self {
            current: CURRENT,
            latest: None,
            rollback: std::fs::read_to_string(path.with_added_extension("rollback")).ok(),
            supported: SUPPORTED,
            busy: false,
            restarting: false,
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
    launch(app.clone(), &mut server, request.install, false);
    Ok(Json(serde_json::json!(server.updates)))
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
    ) -> Option<String> {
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
        self.0.take().map(|(_, window, _)| window)
    }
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
    let key = pending
        .take_due(&schedule, now + chrono::Duration::minutes(2), None, false)
        .unwrap();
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
            {
                let mut server = app.lock().await;
                let window = pending.take_due(
                    &server.config.updates,
                    now,
                    last.as_deref(),
                    server.updates.busy,
                );
                let due = window.is_some();
                if !server.updates.busy && (due || next <= Instant::now()) {
                    if let Some(window) = window {
                        last = Some(window.clone());
                        if crate::config::write(&attempts, &window).is_err() {
                            server.updates.message =
                                "Cannot record scheduled update attempt".into();
                            continue;
                        }
                    }
                    next = Instant::now() + Duration::from_secs(21600);
                    launch(app.clone(), &mut server, due, due);
                }
            }
            tokio::time::sleep(Duration::from_secs(15)).await;
        }
    });
}

fn safe_to_restart(state: &crate::Live, config: &crate::Config) -> bool {
    state.current(config).power == Power::Online && state.decision(config).action == Action::Idle
}

fn launch(app: Shared, server: &mut crate::Server, install: bool, automatic: bool) {
    server.updates.busy = true;
    server.updates.message = if install {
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
        let result =
            tokio::task::spawn_blocking(move || stage(&path, install, rejected.as_deref())).await;
        if automatic && matches!(&result, Ok(Ok((Some(_), Some(_))))) {
            // Keep the verified candidate while mains power is unavailable.
            // Bound retries so a weekly maintenance window cannot drift indefinitely.
            let mut delay = 15;
            let deadline = Instant::now() + Duration::from_secs(3600);
            loop {
                {
                    let mut server = app.lock().await;
                    if server.config.updates != schedule || server.revision() != revision {
                        break;
                    }
                    if safe_to_restart(&server.live.lock().unwrap(), &server.config) {
                        break;
                    }
                    server.updates.message =
                        "Waiting for mains power to install the scheduled update".into();
                }
                if Instant::now() >= deadline {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(delay)).await;
                delay = (delay * 2).min(120);
            }
        }
        let mut server = app.lock().await;
        let complete = || -> Result<String> {
            let (version, staged) = result??;
            let Some(version) = version else {
                server.updates.latest = None;
                return Ok("Up to date".into());
            };
            server.updates.latest = Some(version.clone());
            let Some(staged) = staged else {
                return Ok(format!("Version {version} available"));
            };
            ensure!(
                !automatic || server.config.updates == schedule,
                "Update schedule changed"
            );
            ensure!(
                revision == server.revision() && crate::config::read(&server.path)? == server.raw,
                "Configuration changed"
            );
            let live = server.live.clone();
            let state = live.lock().unwrap();
            ensure!(
                safe_to_restart(&state, &server.config),
                "Update deferred. Try again on mains power."
            );
            handoff(&server.path, staged, &version)?;
            server.updates.restarting = true;
            server.updates.restart.send_replace(true);
            Ok("Restarting…".into())
        };
        let message = complete().unwrap_or_else(|e| {
            crate::log::record(server.path.parent().unwrap(), format_args!("Update: {e}"));
            format!("Update incomplete · {e}")
        });
        server.updates.message = message;
        server.updates.busy = server.updates.restarting;
    });
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    assets: Vec<Asset>,
}
#[derive(Deserialize)]
struct Asset {
    name: String,
    digest: Option<String>,
}
fn newer(tag: &str) -> Result<Option<String>> {
    let v = Version::parse(tag.trim_start_matches('v'))?;
    ensure!(
        v.major == 0 && v.pre.is_empty() && v.build.is_empty(),
        "Expected a stable 0.y.z release"
    );
    Ok((v > Version::parse(CURRENT)?).then(|| v.to_string()))
}
fn verify(bytes: &[u8], asset: &Asset) -> Result<()> {
    let sha: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    ensure!(
        asset.digest.as_deref() == Some(&format!("sha256:{sha}")),
        "Release checksum mismatch"
    );
    Ok(())
}
fn stage(
    path: &Path,
    install: bool,
    rejected: Option<&str>,
) -> Result<(Option<String>, Option<tempfile::TempPath>)> {
    ensure!(SUPPORTED, "Updates require a production Windows x64 build");
    let agent = ureq::Agent::config_builder()
        .https_only(true)
        .timeout_global(Some(Duration::from_secs(120)))
        .build()
        .new_agent();
    let release: Release = agent
        .get(format!(
            "https://api.github.com/repos/{REPO}/releases/latest"
        ))
        .header("User-Agent", "Windows-NUT-Client")
        .call()?
        .body_mut()
        .read_json()?;
    let version = newer(&release.tag_name)?;
    if !install || version.is_none() || version.as_deref() == rejected {
        return Ok((version, None));
    }
    let asset = release
        .assets
        .iter()
        .find(|a| a.name == "wnc.exe")
        .context("Missing wnc.exe")?;
    let bytes = agent
        .get(format!(
            "https://github.com/{REPO}/releases/download/{}/wnc.exe",
            release.tag_name
        ))
        .call()?
        .body_mut()
        .with_config()
        .limit(100_000_000)
        .read_to_vec()?;
    verify(&bytes, asset)?;
    let exe = std::env::current_exe()?;
    ensure!(
        exe.file_name() == Some("wnc.exe".as_ref()),
        "Run as wnc.exe to update"
    );
    let mut file = tempfile::Builder::new()
        .suffix(".exe")
        .tempfile_in(exe.parent().unwrap())?;
    file.write_all(&bytes)?;
    file.as_file().sync_all()?;
    let staged = file.into_temp_path();
    let mut cmd = std::process::Command::new(&staged);
    cmd.arg("--check").arg("--config").arg(path);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x08000000);
    let mut child = cmd.spawn()?;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(status) = child.try_wait()? {
            ensure!(status.success(), "New release failed configuration check");
            break;
        }
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            anyhow::bail!("Configuration check timed out")
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    // Copy the recovery executable while polling is still independent of installation.
    let backup = tempfile::NamedTempFile::new_in(exe.parent().unwrap())?.into_temp_path();
    std::fs::copy(&exe, &backup)?;
    backup.persist(exe.with_file_name("wnc.previous.exe"))?;
    Ok((version, Some(staged)))
}

fn handoff(path: &Path, staged: tempfile::TempPath, version: &str) -> Result<()> {
    use std::{fs, process::Command};
    let exe = std::env::current_exe()?;
    let previous = exe.with_file_name("wnc.previous.exe");
    let marker = path.with_added_extension("update");
    // Keep the installed path launchable throughout. The helper waits
    // for monitor exit before replacing it in a single same-volume move.

    crate::config::write(&marker, &chrono::Utc::now().timestamp_millis().to_string())?;
    let mut cmd = Command::new(&previous);
    let args = <crate::Args as clap::Parser>::parse();
    cmd.arg("--finish-update")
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
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x08000000);
    let staged = staged.keep()?;
    if let Err(e) = cmd.spawn() {
        let _ = fs::remove_file(marker);
        let _ = fs::remove_file(staged);
        return Err(e.into());
    }
    Ok(())
}

#[cfg(windows)]
pub fn finish(args: &crate::Args, staged: &Path) -> Result<()> {
    use std::{fs, process::Command, thread::sleep};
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
    lock.lock_shared()?;
    drop(lock);
    // Windows releases the image a little after the configuration lock.
    let mut replaced = false;
    for _ in 0..100 {
        if fs::rename(staged, &exe).is_ok() {
            replaced = true;
            break;
        }
        sleep(Duration::from_millis(50));
    }
    if !replaced {
        let _ = fs::remove_file(staged);
        crate::log::update(
            dir,
            "Cannot replace executable. Restarting original monitor.",
        );
    }
    let launch = || -> Result<bool> {
        let event = crate::ready::Ready::create()?;
        if args.service {
            return restart_service(&event);
        }
        let mut child = match Command::new(&exe)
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
        if let Err(e) = child.kill()
            && child.try_wait()?.is_none()
        {
            return Err(e.into());
        }
        child.wait()?;
        Ok(false)
    };
    if !launch()? {
        ensure!(replaced, "Original monitor failed to start");
        crate::log::update(dir, "Candidate did not start. Restoring previous monitor.");
        let version = std::env::var("WNC_CANDIDATE_VERSION").unwrap_or_else(|_| "unknown".into());
        let _ = crate::config::write(&rollback, &version);
        let deadline = Instant::now() + Duration::from_secs(15);
        while let Err(e) = fs::rename(&previous, &exe) {
            if Instant::now() >= deadline {
                return Err(e.into());
            }
            sleep(Duration::from_millis(100));
        }
        let _ = crate::config::write(&marker, &chrono::Utc::now().timestamp_millis().to_string());
        ensure!(launch()?, "Rollback failed");
    } else if replaced {
        let _ = fs::remove_file(rollback);
    }
    Ok(())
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
    verify(b"abc", &asset).unwrap();
    assert!(verify(b"abd", &asset).is_err());
}
#[cfg(windows)]
fn restart_service(event: &crate::ready::Ready) -> Result<bool> {
    use windows_service::{
        service::{ServiceAccess, ServiceState},
        service_manager::{ServiceManager, ServiceManagerAccess},
    };
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
    let service = manager.open_service(
        crate::service::NAME,
        ServiceAccess::QUERY_STATUS | ServiceAccess::START | ServiceAccess::STOP,
    )?;
    let pause = || std::thread::sleep(Duration::from_millis(100));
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
    if service.start(&[&event.name]).is_ok() {
        for _ in 0..300 {
            if event.signalled() {
                return Ok(true);
            }
            if service
                .query_status()
                .is_ok_and(|s| s.current_state == ServiceState::Stopped)
            {
                return Ok(false);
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
        let _ = service.stop();
        stopped()?;
    }
    Ok(false)
}
