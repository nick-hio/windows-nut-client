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

#[derive(Clone, Default)]
pub struct Hooks(Arc<Vec<Hook>>);
impl Hooks {
    pub fn load(dir: &Path) -> Result<Self> {
        let path = dir.join("hooks.yaml");
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        let hooks: Vec<Hook> = serde_saphyr::from_str(&crate::config::read(&path)?)?;
        ensure!(
            hooks.len() <= 64
                && hooks.iter().all(|h| h.program.is_absolute()
                    && h.after_seconds <= 3600
                    && (h.event != Event::BeforeShutdown || h.after_seconds == 0)),
            "Invalid hook path, count or delay"
        );
        Ok(Self(Arc::new(hooks)))
    }
    pub fn has(&self, event: Event) -> bool {
        self.0.iter().any(|h| h.event == event)
    }
    pub fn fire(&self, dir: &Path, event: Event) {
        if self.has(event) {
            let hooks = self.clone();
            let dir = dir.to_owned();
            tokio::spawn(async move {
                hooks.run(&dir, event).await;
            });
        }
    }
    pub async fn run(&self, dir: &Path, event: Event) {
        let mut jobs = tokio::task::JoinSet::new();
        for (index, h) in self.0.iter().enumerate().filter(|(_, h)| h.event == event) {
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
                if delay > 0 {
                    sleep(Duration::from_secs(delay)).await;
                }
                let result = timeout(Duration::from_secs(30), cmd.status()).await;
                if !matches!(result, Ok(Ok(status)) if status.success()) {
                    crate::log::record(&dir, format_args!("Hook {} failed", index + 1));
                }
            });
        }
        while jobs.join_next().await.is_some() {}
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
