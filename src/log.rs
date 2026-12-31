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

struct Entry {
    dir: PathBuf,
    line: String,
    done: Option<mpsc::Sender<()>>,
}

fn enqueue(dir: &Path, message: impl std::fmt::Display, done: Option<mpsc::Sender<()>>) {
    static QUEUE: OnceLock<SyncSender<Entry>> = OnceLock::new();
    let sender = QUEUE.get_or_init(|| {
        let (sender, receiver) = mpsc::sync_channel::<Entry>(128);
        let _ = std::thread::Builder::new()
            .name("monitor-log".into())
            .spawn(move || {
                for entry in receiver {
                    let _ = append(&entry.dir, &entry.line);
                    if let Some(done) = entry.done {
                        let _ = done.send(());
                    }
                }
            });
        sender
    });
    let _ = sender.try_send(Entry {
        dir: dir.to_owned(),
        line: format!("{} {message}", crate::nut::timestamp()),
        done,
    });
}

// Accelerated monitor tests can fill the shared queue before the writer
// runs. Silence only the simulated task so other tests still see their logs.
#[cfg(test)]
tokio::task_local! { pub static SILENT: (); }

pub fn record(dir: &Path, message: impl std::fmt::Display) {
    #[cfg(test)]
    if SILENT.try_with(|_| ()).is_ok() {
        return;
    }
    enqueue(dir, message, None);
}

// Monitoring has already stopped. Give the writer a bounded chance to
// drain pending events and record the exit without hanging on a stalled disk.
pub fn stopped(dir: &Path) {
    let (done, written) = mpsc::channel();
    enqueue(dir, "Monitoring stopped", Some(done));
    let _ = written.recv_timeout(std::time::Duration::from_millis(250));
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

#[cfg(any(windows, test))]
pub fn update(dir: &Path, message: &str) {
    let _ = append(dir, &format!("{} {message}", crate::nut::timestamp()));
}
