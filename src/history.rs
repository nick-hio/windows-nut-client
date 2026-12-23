//! Bounded overview cache and asynchronous SQLite archive. Never used for shutdown decisions.
use crate::config::Config;
use crate::nut::{Power, Sample};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{self, SyncSender},
    },
};

const DAY: i64 = 86_400_000;
const LIMIT: usize = 86402;

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct Point {
    at: i64,
    power: Power,
    battery: Option<f64>,
    load: Option<f64>,
    gap: bool,
    update: Option<i64>,
}

#[derive(Default)]
pub struct History {
    points: VecDeque<Point>,
    latest: Option<Point>,
    archive: Option<Archive>,
    update: Option<i64>,
}

impl History {
    pub fn record(&mut self, at: i64, sample: &Sample, poll_seconds: u64) {
        let previous = self.latest.as_ref().or(self.points.back());
        let gap = previous.is_some_and(|p| at - p.at > (poll_seconds as i64 + 8) * 1000);
        let point = Point {
            at,
            power: sample.power,
            battery: sample.battery_percent,
            load: sample.load_percent,
            gap: gap || self.update.is_some(),
            update: self.update.take(),
        };
        if let Some(archive) = &mut self.archive {
            archive.send(point);
        }
        self.push(point);
    }
    fn push(&mut self, point: Point) {
        let Point { at, gap, .. } = point;
        let previous = self.latest.as_ref().or(self.points.back());
        if previous.is_some_and(|p| at < p.at) {
            self.points.clear();
            self.latest = None;
        }
        // Retain every transition, including missing metrics, and a reading
        // every 30 seconds in steady state. Keep the newest poll separately.
        if gap
            || self.points.back().is_none_or(|p| {
                p.power != point.power
                    || p.battery.is_some() != point.battery.is_some()
                    || p.load.is_some() != point.load.is_some()
            })
        {
            // Keep the last confirmed reading before the transition or gap.
            if let Some(last) = self.latest.take() {
                self.points.push_back(last);
            }
            self.points.push_back(point);
        } else if self.points.back().is_some_and(|p| at - p.at >= 30_000) {
            self.points.push_back(point);
            self.latest = None;
        } else {
            self.latest = Some(point);
        }
        while self.points.len() >= LIMIT || self.points.get(1).is_some_and(|p| at - p.at > DAY) {
            self.points.pop_front();
        }
    }

    pub fn snapshot(&self) -> Vec<Point> {
        self.points.iter().chain(&self.latest).copied().collect()
    }
}

#[test]
fn retains_transitions_and_latest_but_bounds_history() {
    let mut history = History::default();
    let mut sample = Sample {
        power: Power::Online,
        ..Default::default()
    };
    for t in 0..10 {
        history.record(t * 1000, &sample, 1);
    }
    assert_eq!(history.snapshot().len(), 2);
    sample.power = Power::OnBattery;
    history.record(10_000, &sample, 1);
    history.record(30_000, &sample, 1);
    assert_eq!(history.snapshot()[1].at, 9000);
    assert!(history.snapshot()[3].gap);
    for t in 31..10000 {
        sample.power = if t % 2 == 0 {
            Power::Online
        } else {
            Power::OnBattery
        };
        history.record(t * 1000, &sample, 1);
    }
    assert!(history.snapshot().len() <= LIMIT);
    history.record(DAY * 2, &sample, 1);
    assert_eq!(history.snapshot().len(), 2); // include one pre-window reading
    history.record(0, &sample, 1);
    assert_eq!(history.snapshot()[0].at, 0);
}

#[derive(Clone)]
pub struct Archive {
    path: PathBuf,
    writer: SyncSender<(String, Option<Point>)>,
    source: String,
    days: Arc<AtomicU32>,
    healthy: Arc<AtomicBool>,
    dropped: Option<Option<i64>>,
}

fn source(config: &Config) -> String {
    let n = &config.nut;
    format!("{} @ {}:{}", n.ups, n.host, n.port)
}
impl Archive {
    pub fn open(path: &Path, config: &Config) -> anyhow::Result<Self> {
        let marker = path.with_added_extension("update");
        let path = path.with_added_extension("sqlite3");
        let open_path = path.clone();
        let open = move || -> rusqlite::Result<Connection> {
            let db = Connection::open(&open_path)?;
            db.execute_batch("PRAGMA journal_mode=WAL;
              CREATE TABLE IF NOT EXISTS samples(source TEXT, at INTEGER, point TEXT NOT NULL, PRIMARY KEY(source,at)) WITHOUT ROWID;
              CREATE INDEX IF NOT EXISTS timeline ON samples(at);")?;
            Ok(db)
        };
        let mut connection = open().ok();
        let healthy = Arc::new(AtomicBool::new(connection.is_some()));
        let health = healthy.clone();
        let (writer, rx) = mpsc::sync_channel::<(String, Option<Point>)>(256);
        let days = Arc::new(AtomicU32::new(config.history_days));
        let retention = days.clone();
        let dir = path.parent().unwrap().to_owned();
        std::thread::Builder::new()
            .name("history".into())
            .spawn(move || {
                let mut prune_at = 0;
                let mut persisted_update = None;
                let mut missing = std::collections::HashSet::new();
                // Update downtime belongs to the monitor, even if the user
                // changes UPS while SQLite is unavailable.
                let mut uncommitted = None;
                let mut reported_failure = false;
                for (source, item) in rx {
                    if connection.is_none() {
                        connection = open().ok();
                    }
                    let Some(db) = connection.as_ref() else {
                        if !reported_failure {
                            crate::log::record(
                                &dir,
                                "History unavailable. Retrying on the next poll.",
                            );
                            reported_failure = true;
                        }
                        if let Some(point) = item {
                            missing.insert(source);
                            uncommitted = point.update.or(uncommitted);
                        }
                        continue;
                    };
                    let now = chrono::Utc::now().timestamp_millis();
                    if now >= prune_at || item.is_none() {
                        let days = retention.load(Ordering::Relaxed);
                        if days > 0
                            && db
                                .execute(
                                    "DELETE FROM samples WHERE at < ?1",
                                    [now - DAY * i64::from(days)],
                                )
                                .is_err()
                        {
                            crate::log::record(&dir, "History cleanup failed");
                        }
                        prune_at = now + 3600000;
                    }
                    if let Some(mut point) = item {
                        if missing.remove(&source) || uncommitted.is_some() {
                            point.gap = true;
                            point.update = point.update.or(uncommitted.take());
                        }
                        let saved = db
                            .execute(
                                "INSERT OR REPLACE INTO samples VALUES (?1,?2,?3)",
                                params![source, point.at, serde_json::to_string(&point).unwrap()],
                            )
                            .is_ok();
                        health.store(saved, Ordering::Relaxed);
                        if saved {
                            if reported_failure {
                                crate::log::record(&dir, "History recording resumed");
                                reported_failure = false;
                            }
                            // Only retire the same update marker after SQLite commits.
                            // Keep retrying on a locked file, without delaying UPS polls.
                            persisted_update = point.update.or(persisted_update);
                            if let Some(start) = persisted_update {
                                match std::fs::read_to_string(&marker) {
                                    Ok(raw) if raw != start.to_string() => persisted_update = None,
                                    Ok(_) if std::fs::remove_file(&marker).is_ok() => {
                                        persisted_update = None
                                    }
                                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                                        persisted_update = None
                                    }
                                    _ => {}
                                }
                            }
                        } else {
                            missing.insert(source);
                            uncommitted = point.update;
                            if !reported_failure {
                                crate::log::record(&dir, "History write failed");
                                reported_failure = true;
                            }
                            connection = None;
                        }
                    }
                }
            })?;
        Ok(Self {
            path,
            writer,
            source: source(config),
            days,
            healthy,
            dropped: None,
        })
    }

    pub fn available(&self) -> bool {
        self.healthy.load(Ordering::Relaxed)
    }
    fn send(&mut self, mut point: Point) {
        if let Some(update) = self.dropped.take() {
            point.gap = true;
            point.update = point.update.or(update);
        }
        if self
            .writer
            .try_send((self.source.clone(), Some(point)))
            .is_err()
        {
            self.dropped = Some(point.update);
            self.healthy.store(false, Ordering::Relaxed);
            crate::log::record(self.path.parent().unwrap(), "History queue full");
        }
    }
    pub fn configure(&mut self, config: &Config) {
        self.source = source(config);
        if self.days.swap(config.history_days, Ordering::Relaxed) != config.history_days {
            let _ = self.writer.try_send((String::new(), None));
        }
    }
    fn reader(&self) -> rusqlite::Result<Connection> {
        Connection::open_with_flags(&self.path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
    }

    pub fn restore(&self) -> History {
        self.recent().unwrap_or_else(|e| {
            crate::log::record(
                self.path.parent().unwrap(),
                format_args!("Cannot restore history: {e}"),
            );
            History {
                archive: Some(self.clone()),
                ..Default::default()
            }
        })
    }

    fn recent(&self) -> anyhow::Result<History> {
        let db = self.reader()?;
        let end = chrono::Utc::now().timestamp_millis();
        let mut history = History {
            archive: Some(self.clone()),
            ..Default::default()
        };
        for point in query(&db, &self.source, end - DAY, end)? {
            history.push(point)
        }
        Ok(history)
    }
    pub fn page(&self, request: Page) -> anyhow::Result<serde_json::Value> {
        let db = self.reader()?;
        let sources = db
            .prepare(
                "WITH RECURSIVE sources(name) AS (
                  SELECT min(source) FROM samples
                  UNION ALL
                  SELECT (SELECT min(source) FROM samples WHERE source>name)
                    FROM sources WHERE name IS NOT NULL
                ) SELECT name FROM sources WHERE name IS NOT NULL",
            )?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let name = request.source.unwrap_or_else(|| self.source.clone());
        let now = chrono::Utc::now().timestamp_millis();
        let end = request.end.unwrap_or(now).clamp(0, now);
        let start = end - DAY / 4;
        let older: Option<i64> = db.query_row(
            "SELECT max(at) FROM samples WHERE source=?1 AND at<?2",
            params![name, start],
            |r| r.get(0),
        )?;
        let newer: Option<i64> = db.query_row(
            "SELECT min(at) FROM samples WHERE source=?1 AND at>?2",
            params![name, end],
            |r| r.get(0),
        )?;
        Ok(
            serde_json::json!({"history":query(&db,&name,start,end)?,"start":start,"end":end,"older":older,"newer":newer.map(|at|(at+DAY/4).min(now)),"source":name,"sources":sources}),
        )
    }
}
fn query(db: &Connection, name: &str, start: i64, end: i64) -> anyhow::Result<Vec<Point>> {
    // One preceding sample distinguishes a continuing outage from a new event.
    let mut stmt=db.prepare("SELECT point FROM samples WHERE source=?1 AND at BETWEEN COALESCE((SELECT max(at) FROM samples WHERE source=?1 AND at<?2),?2) AND ?3 ORDER BY at")?;
    let mut rows = stmt.query(params![name, start, end])?;
    let mut points = vec![];
    while let Some(row) = rows.next()? {
        if let Ok(point) = serde_json::from_str(&row.get::<_, String>(0)?) {
            points.push(point);
        } else if let Some(path) = db.path().and_then(|s| Path::new(s).parent()) {
            crate::log::record(path, "Skipping malformed history row");
        }
    }
    Ok(points)
}

#[derive(Deserialize)]
pub struct Page {
    pub end: Option<i64>,
    pub source: Option<String>,
}

impl History {
    pub fn pending_update(&self) -> Option<i64> {
        self.update
            .or_else(|| self.archive.as_ref()?.dropped.flatten())
    }
    pub fn resume(&mut self, update: Option<i64>) {
        self.update = update;
    }
}

#[test]
fn archive_pages_separate_sources_and_prune_across_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.yaml");
    let mut config = crate::config::parse(
        include_str!("../config.example.yaml"),
        &crate::config::Secrets::test(),
    )
    .unwrap();
    let mut archive = Archive::open(&path, &config).unwrap();
    let mut history = archive.recent().unwrap();
    let now = chrono::Utc::now().timestamp_millis();
    let sample = Sample {
        power: Power::Online,
        ..Default::default()
    };
    history.record(now - 2 * DAY, &sample, 5);
    history.resume(Some(now - 3000));
    history.record(now, &sample, 5);
    let count = |expected| {
        for _ in 0..100 {
            let n: i64 = Connection::open(path.with_added_extension("sqlite3"))
                .unwrap()
                .query_row("SELECT count(*) FROM samples", [], |r| r.get(0))
                .unwrap();
            if n == expected {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("Expected {expected} rows");
    };
    count(2);
    let page = archive
        .page(Page {
            end: None,
            source: None,
        })
        .unwrap();
    assert_eq!(page["older"], now - 2 * DAY);
    assert_eq!(
        archive.recent().unwrap().snapshot().last().unwrap().update,
        Some(now - 3000)
    );
    config.nut.ups = "different".into();
    config.history_days = 1;
    archive.configure(&config);
    count(1);
    assert!(archive.recent().unwrap().snapshot().is_empty());
}

#[test]
fn restore_failure_preserves_writer() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.yaml");
    let config = crate::config::parse(
        include_str!("../config.example.yaml"),
        &crate::config::Secrets::test(),
    )
    .unwrap();
    let archive = Archive::open(&path, &config).unwrap();
    let db = Connection::open(&archive.path).unwrap();
    db.execute(
        "INSERT INTO samples VALUES (?1,1,'invalid')",
        [&archive.source],
    )
    .unwrap();
    let mut unavailable = archive.clone();
    unavailable.path = dir.path().join("missing.sqlite3");
    let mut history = unavailable.restore();
    history.record(chrono::Utc::now().timestamp_millis(), &Sample::default(), 5);
    for _ in 0..100 {
        if db
            .query_row("SELECT count(*) FROM samples WHERE at>1", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap()
            == 1
        {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    panic!("No readings persisted after a failed restore");
}

#[test]
fn retry_unavailable_storage_and_break_lines_after_failed_inserts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.yaml");
    let config = crate::config::parse(
        include_str!("../config.example.yaml"),
        &crate::config::Secrets::test(),
    )
    .unwrap();
    let db_path = path.with_added_extension("sqlite3");
    std::fs::create_dir(&db_path).unwrap();
    let archive = Archive::open(&path, &config).unwrap();
    assert!(!archive.available());
    let mut history = archive.restore();
    std::fs::remove_dir(&db_path).unwrap();
    let wait = |expected: bool| {
        for _ in 0..150 {
            if archive.available() == expected {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("History availability did not become {expected}");
    };
    let now = chrono::Utc::now().timestamp_millis();
    history.record(now - 2000, &Sample::default(), 5);
    wait(true);
    let db = Connection::open(&db_path).unwrap();
    db.execute_batch("CREATE TRIGGER test_failure BEFORE INSERT ON samples BEGIN SELECT RAISE(FAIL, 'test'); END;").unwrap();
    let marker = path.with_added_extension("update");
    std::fs::write(&marker, (now - 1500).to_string()).unwrap();
    history.resume(Some(now - 1500));
    history.record(now - 1000, &Sample::default(), 5);
    wait(false);
    assert!(marker.exists());
    db.execute_batch("DROP TRIGGER test_failure;").unwrap();
    history.record(now, &Sample::default(), 5);
    wait(true);
    let points = archive.recent().unwrap().snapshot();
    assert_eq!(points.len(), 2);
    assert!(points[1].gap);
    assert_eq!(points[1].update, Some(now - 1500));
    for _ in 0..100 {
        if !marker.exists() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("Marker remained after successful write");
}

#[test]
fn update_gap_survives_a_source_change_before_the_first_poll() {
    let mut old = History::default();
    old.resume(Some(123));
    let mut new = History::default();
    new.resume(old.pending_update());
    new.record(456, &Sample::default(), 5);
    assert_eq!(new.snapshot()[0].update, Some(123));
    assert_eq!(new.pending_update(), None);
}
