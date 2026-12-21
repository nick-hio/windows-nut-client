// Keep a bounded, best-effort diagnostic history beside the protected settings.
// Only pass fixed messages, validated machine IDs and sanitized errors here.
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::Path,
    sync::Mutex,
};

pub fn record(dir: &Path, message: impl std::fmt::Display) {
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap();
    let line = format!("{} {message}", crate::nut::timestamp());
    let _ = writeln!(io::stderr(), "{line}");
    if let Err(err) = append(dir, &line) {
        let _ = writeln!(io::stderr(), "Cannot write monitor.log: {err}");
    }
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
