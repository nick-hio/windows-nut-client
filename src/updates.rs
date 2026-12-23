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
    supported: bool,
    busy: bool,
    pub restarting: bool,
    message: String,
    #[serde(skip)]
    restart: watch::Sender<bool>,
}
impl State {
    pub fn new(restart: watch::Sender<bool>) -> Self {
        Self {
            current: CURRENT,
            latest: None,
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

pub fn start(app: Shared) {
    if !SUPPORTED {
        return;
    }
    tokio::spawn(async move {
        let mut next = Instant::now();
        let mut last = None;
        loop {
            let now = Local::now();
            {
                let mut server = app.lock().await;
                let schedule = &server.config.updates;
                let due = schedule.enabled
                    && schedule.day == now.weekday().num_days_from_sunday()
                    && schedule.time == now.format("%H:%M").to_string()
                    && last != Some(now.date_naive());
                if !server.updates.busy && (due || next <= Instant::now()) {
                    if due {
                        last = Some(now.date_naive());
                    }
                    next = Instant::now() + Duration::from_secs(21600);
                    launch(app.clone(), &mut server, due, due);
                }
            }
            tokio::time::sleep(Duration::from_secs(15)).await;
        }
    });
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
    let schedule = server.config.updates.clone();
    let revision = server.revision();
    tokio::spawn(async move {
        let result = tokio::task::spawn_blocking(move || stage(&path, install)).await;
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
                state.current(&server.config).power == Power::Online
                    && state.decision(&server.config).action == Action::Idle,
                "Update deferred. Waiting for confirmed mains power."
            );
            handoff(&server.path, staged)?;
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
fn stage(path: &Path, install: bool) -> Result<(Option<String>, Option<tempfile::TempPath>)> {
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
    if !install || version.is_none() {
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
    ensure!(
        cmd.status()?.success(),
        "New release failed configuration check"
    );
    Ok((version, Some(staged)))
}

fn handoff(path: &Path, staged: tempfile::TempPath) -> Result<()> {
    use std::{fs, process::Command};
    let exe = std::env::current_exe()?;
    let previous = exe.with_file_name("wnc.previous.exe");
    let marker = path.with_added_extension("update");
    let _ = fs::remove_file(&previous);
    fs::rename(&exe, &previous)?;
    let launch = || -> Result<()> {
        staged.persist_noclobber(&exe)?;
        crate::config::write(&marker, &chrono::Utc::now().timestamp_millis().to_string())?;
        let mut cmd = Command::new(&previous);
        cmd.arg("--finish-update").args(std::env::args_os().skip(1));
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x08000000);
        cmd.spawn()?;
        Ok(())
    };
    if let Err(e) = launch() {
        let _ = fs::remove_file(marker);
        fs::rename(previous, exe)?;
        return Err(e);
    }
    Ok(())
}

#[cfg(windows)]
pub fn finish(args: &crate::Args) -> Result<()> {
    use std::{fs, os::windows::process::CommandExt, process::Command, thread::sleep};
    let previous = std::env::current_exe()?;
    ensure!(
        previous.file_name() == Some("wnc.previous.exe".as_ref()),
        "Invalid update helper"
    );
    let exe = previous.with_file_name("wnc.exe");
    let path = args
        .config
        .clone()
        .unwrap_or_else(|| exe.with_file_name("config.yaml"));
    let marker = path.with_added_extension("update");
    ensure!(marker.is_file(), "No update in progress");
    let lock = fs::File::open(path.with_added_extension("lock"))?;
    lock.lock_shared()?;
    drop(lock);
    let launch = || -> Result<bool> {
        if args.service {
            let sc = std::path::PathBuf::from(
                std::env::var_os("SystemRoot").context("Missing SystemRoot")?,
            )
            .join("System32/sc.exe");
            for _ in 0..20 {
                if Command::new(&sc)
                    .args(["start", crate::service::NAME])
                    .creation_flags(0x08000000)
                    .status()?
                    .success()
                {
                    break;
                }
                sleep(Duration::from_millis(250));
            }
        } else {
            let mut child = Command::new(&exe)
                .args(std::env::args_os().skip(2))
                .spawn()?;
            for _ in 0..150 {
                if !marker.exists() {
                    return Ok(true);
                }
                if child.try_wait()?.is_some() {
                    return Ok(false);
                }
                sleep(Duration::from_millis(100));
            }
            // Never roll back over a process that is still starting.
            return Ok(true);
        }
        for _ in 0..150 {
            if !marker.exists() {
                return Ok(true);
            }
            sleep(Duration::from_millis(100));
        }
        Ok(false)
    };
    if !launch().unwrap_or(false) && marker.exists() {
        fs::rename(&previous, &exe)?;
        ensure!(launch()?, "Rollback failed");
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
