//! Editing hook commands requires a code issued on the monitor PC.
//! Never interpolate NUT data into a command line.
use crate::nut::Power;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};
use tokio::{
    process::Command,
    sync::Semaphore,
    time::{sleep, timeout},
};

#[derive(Deserialize, Serialize, Clone, Copy, PartialEq)]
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
#[derive(Deserialize, Serialize, Clone)]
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
        let hooks = parse(&read(&path)?)?;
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
                let result = timeout(Duration::from_secs(30), cmd.status()).await;
                if !matches!(result, Ok(Ok(status)) if status.success()) {
                    crate::log::record(&dir, format_args!("Hook {} failed", index + 1));
                }
            });
        }
        jobs
    }
}

fn read(path: &Path) -> Result<String> {
    if !path.try_exists()? {
        return Ok("[]\n".to_owned());
    }
    crate::config::read(path)
}

// The editor JSON needs args even when the YAML can omit them.
fn hook_yaml(entries: Vec<Hook>) -> Result<String> {
    #[derive(Serialize)]
    struct YamlHook {
        event: Event,
        program: PathBuf,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        after_seconds: u64,
    }
    let hooks: Vec<_> = entries
        .into_iter()
        .map(
            |Hook {
                 event,
                 program,
                 args,
                 after_seconds,
             }| YamlHook {
                event,
                program,
                args,
                after_seconds,
            },
        )
        .collect();
    crate::config::block_yaml(&hooks)
}

#[test]
fn form_yaml_preserves_hook_arguments() {
    let hook = Hook {
        event: Event::Online,
        program: std::env::current_exe().unwrap(),
        args: vec![],
        after_seconds: 2,
    };
    let mut with_args = hook.clone();
    with_args.args = vec!["first".into(), "".into(), "a: b".into()];
    let raw = hook_yaml(vec![hook, with_args.clone()]).unwrap();
    assert!(raw.contains("  args:\n    - first"));
    assert_eq!(raw.matches("  args:").count(), 1);
    let parsed = parse(&raw).unwrap();
    assert!(parsed[0].args.is_empty());
    assert_eq!(parsed[1].args, with_args.args);
    assert_eq!(parsed[1].after_seconds, 2);
    assert!(parse(&hook_yaml(vec![]).unwrap()).unwrap().is_empty());
}

fn parse(raw: &str) -> Result<Vec<Hook>> {
    let entries: Vec<Hook> = serde_saphyr::from_str(raw)?;
    ensure!(entries.len() <= MAX_JOBS, "Use at most 64 hooks");
    for (i, h) in entries.iter().enumerate() {
        ensure!(
            h.program.is_absolute()
                && !h.program.to_string_lossy().contains(['\0', '\r', '\n'])
                && !h.args.iter().any(|arg| arg.contains('\0')),
            "Hook {} needs an absolute single-line program path and arguments without NUL characters",
            i + 1
        );
        ensure!(
            h.after_seconds <= 3600 && (h.event != Event::BeforeShutdown || h.after_seconds == 0),
            "Hook {} needs a delay of 0–3600 seconds, or 0 for before_shutdown",
            i + 1
        );
    }
    Ok(entries)
}

// The CLI and dashboard run in different processes. Do not remove a code
// issued between the final validity check and consumption of the old one.
fn lock_permit(permit: &Path) -> Result<std::fs::File> {
    let lock = std::fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(permit.with_added_extension("lock"))?;
    lock.try_lock()?;
    Ok(lock)
}

pub fn issue_code(config: &Path) -> Result<()> {
    let permit = config.with_added_extension("hooks-key");
    let _lock = lock_permit(&permit).context(
        "Cannot lock the hook code file. Check permissions or retry after the current save.",
    )?;
    eprintln!("Before entering the code, verify the dashboard port in monitor.log.");
    crate::auth::issue_code(&permit)
}

#[test]
fn cannot_replace_a_code_while_saving() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.yaml");
    let permit = config.with_added_extension("hooks-key");
    let _lock = lock_permit(&permit).unwrap();
    assert!(
        issue_code(&config)
            .unwrap_err()
            .to_string()
            .contains("Cannot lock")
    );
    assert!(!permit.exists());
}

fn overlaps_config(config: &Path, hooks: &Path) -> Result<bool> {
    if !hooks.try_exists()? {
        return Ok(false);
    }
    let config = config.canonicalize()?;
    let hooks = hooks.canonicalize()?;
    Ok(config == hooks || (cfg!(windows) && config.as_os_str().eq_ignore_ascii_case(&hooks)))
}

#[test]
fn editor_distinguishes_config_from_hooks() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.yaml");
    let hooks = dir.path().join("hooks.yaml");
    std::fs::write(&config, "").unwrap();
    assert!(!overlaps_config(&config, &hooks).unwrap());
    std::fs::write(&hooks, "").unwrap();
    assert!(!overlaps_config(&config, &hooks).unwrap());
    assert!(overlaps_config(&hooks, &hooks).unwrap());
    #[cfg(windows)]
    assert!(overlaps_config(&dir.path().join("HOOKS.YAML"), &hooks).unwrap());
}

// A dashboard session alone must never grant the ability to run programs
// as the monitor account (potentially SYSTEM). Require proof of write access
// to the private configuration directory for both read and write.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    code: String,
    revision: Option<String>,
    yaml: Option<String>,
    entries: Option<Vec<Hook>>,
    #[serde(default)]
    save: bool,
}

pub async fn edit(
    axum::extract::State(app): axum::extract::State<crate::Shared>,
    headers: axum::http::HeaderMap,
    axum::Json(edit): axum::Json<Edit>,
) -> crate::Reply {
    use axum::http::StatusCode;
    let mut server = app.lock().await;
    server.authorize(&headers)?;
    let permit = server.path.with_added_extension("hooks-key");
    if !crate::auth::valid_code(&permit, &edit.code) {
        return Err((
            StatusCode::FORBIDDEN,
            "Run wnc.exe --edit-hooks in the running monitor’s installation folder with its --config path, if set.".into(),
        ));
    }
    let path = server.path.with_file_name("hooks.yaml");
    let io = |_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Cannot access hooks.yaml".to_owned(),
        )
    };
    if overlaps_config(&server.path, &path).map_err(io)? {
        return Err((
            StatusCode::CONFLICT,
            "Use a different --config file from hooks.yaml.".into(),
        ));
    }
    let current = read(&path).map_err(io)?;
    let mut revision = crate::config::digest(&current);
    let invalid = |e: anyhow::Error| (StatusCode::UNPROCESSABLE_ENTITY, e.to_string());
    let editing = edit.entries.is_some() || edit.yaml.is_some();
    // A form/YAML conversion must not silently adopt a newer disk revision.
    let conflict = || {
        (
            StatusCode::CONFLICT,
            "Hooks changed. Reopen the editor.".to_owned(),
        )
    };
    if (editing || edit.save) && edit.revision.as_ref() != Some(&revision) {
        return Err(conflict());
    }
    let raw = match (edit.yaml, edit.entries) {
        (Some(raw), None) => crate::config::normalize(&raw),
        (None, Some(entries)) => hook_yaml(entries).map_err(invalid)?,
        (None, None) if !edit.save => current,
        _ => return Err(invalid(anyhow::anyhow!("Supply either entries or YAML"))),
    };
    if !editing && raw.len() > 65536 {
        return Ok(axum::Json(serde_json::json!({
            "revision":revision, "yaml":raw, "entries":null,
            "problem":"Reduce hooks.yaml to 64 KiB before saving."
        })));
    }
    if editing && raw.len() > 65536 {
        return Err(invalid(anyhow::anyhow!(
            "Hooks exceed the editor limit of 64 KiB"
        )));
    }
    let entries = match parse(&raw) {
        Ok(entries) => entries,
        Err(err) if !editing => {
            return Ok(axum::Json(serde_json::json!({
                "revision":revision, "yaml":raw, "entries":null, "problem":err.to_string()
            })));
        }
        Err(err) => return Err(invalid(err)),
    };
    if edit.save {
        if server.updates.restarting {
            return Err((StatusCode::CONFLICT, "Restarting for update".into()));
        }
        let permissions = || {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Cannot use the hook code file. Check folder permissions and retry.".to_owned(),
            )
        };
        let _lock = lock_permit(&permit).map_err(|err| {
            if matches!(err.downcast_ref(), Some(std::fs::TryLockError::WouldBlock)) {
                (
                    StatusCode::CONFLICT,
                    "Hook code file is busy. Retry in a moment.".to_owned(),
                )
            } else {
                permissions()
            }
        })?;
        if !crate::auth::valid_code(&permit, &edit.code) {
            return Err((
                StatusCode::FORBIDDEN,
                "Run wnc.exe --edit-hooks for a new code.".into(),
            ));
        }
        // A local edit can land during parsing or format conversion.
        if crate::config::digest(&read(&path).map_err(io)?) != revision {
            return Err(conflict());
        }
        std::fs::remove_file(permit).map_err(|_| permissions())?;
        crate::config::write(&path, &raw).map_err(|_| (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Cannot write hooks.yaml. Check permissions and run wnc.exe --edit-hooks for a new code.".into()
        ))?;
        revision = crate::config::digest(&raw);
        server.hooks.entries = Arc::new(entries.clone());
        server.live.lock().unwrap().hooks = server.hooks.clone();
    }
    Ok(axum::Json(serde_json::json!({
        "revision":revision, "yaml":raw, "entries":entries
    })))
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
