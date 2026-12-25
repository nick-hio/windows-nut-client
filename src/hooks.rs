//! Only a local administrator can configure executable paths and arguments.
//! Never interpolate NUT data into a command line.
use crate::nut::Power;
use anyhow::{Result, ensure};
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};
use tokio::{
    process::Command,
    sync::Semaphore,
    task::spawn_blocking,
    time::{sleep, timeout},
};

#[derive(Deserialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    Online,
    OnBattery,
    LowBattery,
    ForcedShutdown,
    Calibrating,
    Unknown,
    Pending,
    BeforeShutdown,
    Shutdown,
    AfterShutdown,
}
impl From<Power> for Event {
    fn from(p: Power) -> Self {
        match p {
            Power::Online => Self::Online,
            Power::OnBattery => Self::OnBattery,
            Power::LowBattery => Self::LowBattery,
            Power::ForcedShutdown => Self::ForcedShutdown,
            Power::Calibrating => Self::Calibrating,
            Power::Unknown => Self::Unknown,
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hook {
    event: Event,
    program: PathBuf,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    after_seconds: u64,
}

const MAX_JOBS: usize = 64;

#[derive(Clone)]
pub struct Hooks {
    entries: Arc<Vec<Hook>>,
    slots: Arc<Semaphore>,
}
impl Default for Hooks {
    fn default() -> Self {
        Self {
            entries: Arc::default(),
            slots: Arc::new(Semaphore::new(MAX_JOBS)),
        }
    }
}
impl Hooks {
    pub fn load(dir: &Path) -> Result<Self> {
        let path = dir.join("hooks.yaml");
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        let hooks: Vec<Hook> = serde_saphyr::from_str(&crate::config::read(&path)?)?;
        ensure!(
            hooks.len() <= MAX_JOBS
                && hooks.iter().all(|h| h.program.is_absolute()
                    && h.after_seconds <= 3600
                    && (h.event != Event::BeforeShutdown || h.after_seconds == 0)),
            "Invalid hook path, count or delay"
        );
        Ok(Self {
            entries: Arc::new(hooks),
            ..Self::default()
        })
    }
    pub fn has(&self, event: Event) -> bool {
        self.entries.iter().any(|h| h.event == event)
    }
    pub fn fire(&self, dir: &Path, event: Event) {
        self.dispatch(dir, event).detach_all();
    }
    pub async fn run(&self, dir: &Path, event: Event) {
        let mut jobs = self.dispatch(dir, event);
        while jobs.join_next().await.is_some() {}
    }
    fn dispatch(&self, dir: &Path, event: Event) -> tokio::task::JoinSet<()> {
        let mut jobs = tokio::task::JoinSet::new();
        for (index, h) in self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, h)| h.event == event)
        {
            // Reserve before spawning, including the delay. A flapping UPS must
            // neither build an unbounded backlog nor block the poller.
            let Ok(slot) = self.slots.clone().try_acquire_owned() else {
                crate::log::record(
                    dir,
                    format_args!("Hook {} skipped: job limit reached", index + 1),
                );
                continue;
            };
            let mut cmd = Command::new(&h.program);
            cmd.args(&h.args)
                .current_dir(dir)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .env_remove("WNC_ADMIN_TOKEN")
                .env_remove("NUT_PASSWORD")
                .kill_on_drop(true);
            let delay = h.after_seconds;
            let dir = dir.to_owned();
            jobs.spawn(async move {
                let _slot = slot;
                if delay > 0 {
                    sleep(Duration::from_secs(delay)).await;
                }
                // Windows can take seconds to open a program on a network share.
                // Never start one on the poller's thread.
                let result = timeout(Duration::from_secs(30), async {
                    spawn_blocking(move || cmd.spawn()).await??.wait().await
                })
                .await;
                if !matches!(result, Ok(Ok(status)) if status.success()) {
                    crate::log::record(&dir, format_args!("Hook {} failed", index + 1));
                }
            });
        }
        jobs
    }
}

#[tokio::test]
async fn runs_only_matching_local_commands() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("hooks.yaml");
    std::fs::write(&file, "- event: online\n  program: relative.exe").unwrap();
    assert!(Hooks::load(dir.path()).is_err());
    // Use the same child on both platforms. Shell quoting and redirection
    // would test the shell instead of the executable/argv hook interface.
    let program = std::env::current_exe().unwrap();
    let args = "['--exact', 'hooks::write_hook_fixture', '--ignored']";
    std::fs::write(
        &file,
        format!(
            "- event: online\n  program: '{}'\n  args: {args}",
            program.display()
        ),
    )
    .unwrap();
    let hooks = Hooks::load(dir.path()).unwrap();
    hooks.run(dir.path(), Event::OnBattery).await;
    let output = dir.path().join("hook.txt");
    assert!(!output.exists());
    hooks.run(dir.path(), Event::Online).await;
    assert_eq!(std::fs::read_to_string(output).unwrap().trim(), "ok");
}

#[test]
#[ignore = "subprocess fixture for runs_only_matching_local_commands"]
fn write_hook_fixture() {
    assert!(Path::new("hooks.yaml").is_file());
    assert!(std::env::var_os("NUT_PASSWORD").is_none());
    std::fs::write("hook.txt", "ok").unwrap();
}

#[tokio::test(start_paused = true)]
async fn delayed_hooks_share_capacity_across_transitions() {
    let dir = tempfile::tempdir().unwrap();
    let program = std::env::current_exe().unwrap();
    std::fs::write(
        dir.path().join("hooks.yaml"),
        format!(
            "- event: online\n  program: '{}'\n  after_seconds: 3600",
            program.display()
        ),
    )
    .unwrap();
    let hooks = Hooks::load(dir.path()).unwrap();
    for _ in 0..MAX_JOBS {
        hooks.clone().fire(dir.path(), Event::Online);
    }
    assert_eq!(hooks.slots.available_permits(), 0);
    assert!(hooks.dispatch(dir.path(), Event::Online).is_empty());
}
