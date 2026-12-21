// Keep diagnostics off the monitoring path, including when a console or disk
// blocks. Drop messages if the bounded queue fills. Never enqueue credentials.
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        mpsc::{self, SyncSender},
    },
};

pub fn record(dir: &Path, message: impl std::fmt::Display) {
    static QUEUE: OnceLock<SyncSender<(PathBuf, String)>> = OnceLock::new();
    let sender = QUEUE.get_or_init(|| {
        let (sender, receiver) = mpsc::sync_channel::<(PathBuf, String)>(128);
        let _ = std::thread::Builder::new()
            .name("monitor-log".into())
            .spawn(move || {
                for (dir, line) in receiver {
                    let _ = append(&dir, &line);
                }
            });
        sender
    });
    let _ = sender.try_send((
        dir.to_owned(),
        format!("{} {message}", crate::nut::timestamp()),
    ));
}

// On a fatal startup error the process may exit before the queue drains.
pub fn startup_failure(dir: &Path) {
    let _ = append(
        dir,
        &format!(
            "{} Monitor failed. Check configuration, credentials and directory access.",
            crate::nut::timestamp()
        ),
    );
}

fn append(dir: &Path, line: &str) -> io::Result<()> {
    let file = dir.join("monitor.log");
    if file.metadata().is_ok_and(|m| m.len() >= 1024 * 1024) {
        fs::rename(&file, dir.join("monitor.log.old"))?;
    }
    writeln!(
        OpenOptions::new().create(true).append(true).open(file)?,
        "{line}"
    )
}
