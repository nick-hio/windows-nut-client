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
        atomic::{AtomicU32, Ordering},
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
        if let Some(archive) = &self.archive {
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

    pub fn has_polled(&self) -> bool {
        self.update.is_none()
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
}

fn source(config: &Config) -> String {
    let n = &config.nut;
    format!("{} @ {}:{}", n.ups, n.host, n.port)
}
impl Archive {
    pub fn open(path: &Path, config: &Config) -> anyhow::Result<Self> {
        let path = path.with_added_extension("sqlite3");
        let db = Connection::open(&path)?;
        db.execute_batch("PRAGMA journal_mode=WAL;
          CREATE TABLE IF NOT EXISTS samples(source TEXT, at INTEGER, point TEXT NOT NULL, PRIMARY KEY(source,at)) WITHOUT ROWID;
          CREATE INDEX IF NOT EXISTS timeline ON samples(at);")?;
        let (writer, rx) = mpsc::sync_channel::<(String, Option<Point>)>(256);
        let days = Arc::new(AtomicU32::new(config.history_days));
        let retention = days.clone();
        let dir = path.parent().unwrap().to_owned();
        std::thread::Builder::new()
            .name("history".into())
            .spawn(move || {
                let mut prune_at = 0;
                for (source, item) in rx {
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
                    if let Some(point) = item
                        && db
                            .execute(
                                "INSERT OR REPLACE INTO samples VALUES (?1,?2,?3)",
                                params![source, point.at, serde_json::to_string(&point).unwrap()],
                            )
                            .is_err()
                    {
                        crate::log::record(&dir, "History write failed");
                    }
                }
            })?;
        Ok(Self {
            path,
            writer,
            source: source(config),
            days,
        })
    }

    fn send(&self, point: Point) {
        if self
            .writer
            .try_send((self.source.clone(), Some(point)))
            .is_err()
        {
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
            .prepare("SELECT DISTINCT source FROM samples")?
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
