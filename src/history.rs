//! Bounded overview cache and asynchronous SQLite archive. Never used for shutdown decisions.
use crate::config::{Config, Nut};
use crate::nut::{Power, Sample};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    monitor_only: bool,
}

#[derive(Default)]
pub struct History {
    points: VecDeque<Point>,
    latest: Option<Point>,
    archive: Option<Archive>,
    monitor_only: bool,
    previous_interval: u64,
    sequence: u64,
    run: Run,
}

// Names a run of readings that only grows at the end and expires at the front.
// Random, so that a dashboard cannot mistake one monitor process for another.
struct Run(u64);
impl Default for Run {
    fn default() -> Self {
        Self(RandomState::new().build_hasher().finish())
    }
}

#[derive(Default)]
pub struct Changes {
    pub history: Vec<Point>,
    /// Identifies this view. Empty before the first reading.
    pub cursor: String,
    /// The dashboard keeps its readings from the first of these times until
    /// just before the second, then adds `history`. None replaces them all.
    pub keep: Option<(i64, i64)>,
}

impl History {
    pub fn for_monitor(archive: Option<&Archive>, nut: &Nut) -> Self {
        // Share the writer and retention policy. Only the PC needs a cached
        // overview, even when storage is unavailable.
        Self {
            archive: archive.map(|a| Archive {
                source: nut.source(),
                prior: Arc::new(OnceLock::from(Vec::new())),
                ..a.clone()
            }),
            monitor_only: true,
            ..Default::default()
        }
    }

    // Enqueue under the poller's lock but wait for the writer only after
    // releasing it. The sequence catches polls racing the acknowledgement.
    pub fn checkpoint(&self) -> anyhow::Result<(u64, mpsc::Receiver<bool>)> {
        let (tx, rx) = mpsc::channel();
        let archive = self
            .archive
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("No history writer"))?;
        let last = self
            .latest
            .as_ref()
            .or(self.points.back())
            .ok_or_else(|| anyhow::anyhow!("No UPS reading yet"))?;
        anyhow::ensure!(
            !archive.dropped
                && archive
                    .writer
                    .try_send(Job::Flush(archive.source.clone(), *last, tx))
                    .is_ok(),
            "History queue unavailable"
        );
        Ok((self.sequence, rx))
    }
    pub fn unchanged_since(&self, sequence: u64) -> bool {
        self.sequence == sequence
    }
    pub fn recorded_after(&self, start: i64) -> bool {
        self.latest
            .as_ref()
            .or(self.points.back())
            .is_some_and(|p| p.at > start)
    }
    pub fn stop_recording(&mut self) {
        self.archive = None;
    }
    pub fn record(&mut self, at: i64, sample: &Sample, poll_seconds: u64) {
        self.sequence = self.sequence.wrapping_add(1);
        // A quicker schedule can take effect partway through the old wait.
        // Only the first sample after the change spans both intervals.
        let interval = poll_seconds.max(self.previous_interval);
        self.previous_interval = poll_seconds;
        let previous = self.latest.as_ref().or(self.points.back());
        let gap = previous.map_or(self.archive.is_some(), |p| {
            at - p.at > (interval as i64 + 8) * 1000
        });
        let point = Point {
            at,
            power: sample.power,
            battery: sample.battery_percent,
            load: sample.load_percent,
            gap,
            update: None,
            monitor_only: self.monitor_only,
        };
        if let Some(archive) = &mut self.archive {
            archive.send(point);
        }
        if point.monitor_only {
            self.latest = Some(point);
        } else {
            self.push(point);
        }
    }
    fn push(&mut self, point: Point) {
        let Point { at, gap, .. } = point;
        let previous = self.latest.as_ref().or(self.points.back());
        if previous.is_some_and(|p| at < p.at) {
            self.points.clear();
            self.latest = None;
            self.run = Run::default();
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
        if self.points.len() >= LIMIT {
            // This drops a reading inside the window, behind archived ones.
            self.run = Run::default();
        }
        while self.points.len() >= LIMIT || self.points.get(1).is_some_and(|p| at - p.at > DAY) {
            self.points.pop_front();
        }
    }

    pub fn snapshot(&self) -> Vec<Point> {
        self.since("").history
    }

    /// Readings to add to the view that `cursor` names, or all of them if that
    /// view has gone. While the name stays the same, readings before the settled
    /// one never change. They only leave the window, oldest first.
    pub fn since(&self, cursor: &str) -> Changes {
        let (Some(first), Some(settled)) = (self.points.front(), self.points.back()) else {
            return Changes::default();
        };
        let last = self.latest.as_ref().unwrap_or(settled);
        let oldest = last.at - DAY;
        // The writer thread can publish either of these at any moment. Read
        // each once so that the cursor always describes the readings sent.
        let prior = self.archive.as_ref().and_then(|a| a.prior.get());
        // The writer may have recovered a locked marker after the cache
        // compressed the first reading. Include that exact point in Overview.
        let recovered = self.archive.as_ref().and_then(|a| {
            let (source, point) = a.recovered.get()?;
            (source == &a.source && (oldest..=last.at).contains(&point.at)).then_some(point)
        });
        let view = format!(
            "{:x}-{}{}",
            self.run.0,
            u8::from(prior.is_some()),
            u8::from(recovered.is_some())
        );
        let from = cursor
            .rsplit_once('.')
            .filter(|(name, _)| *name == view)
            .and_then(|(_, at)| at.parse().ok());

        // A retry may have read back some live samples. Only prepend readings
        // from before this worker started, until live ones fill the window.
        let prior = match prior {
            Some(prior) if first.at >= oldest => {
                let start = prior.partition_point(|p| p.at < oldest).saturating_sub(1);
                &prior[start..prior.partition_point(|p| p.at < first.at)]
            }
            _ => &[],
        };
        let after = from.unwrap_or(i64::MIN);
        let mut history = prior[prior.partition_point(|p| p.at < after)..].to_vec();
        let live = self.points.partition_point(|p| p.at < after);
        history.extend(self.points.range(live..).chain(&self.latest).copied());
        if let Some(point) = recovered.filter(|p| p.at >= after) {
            let i = history.partition_point(|p| p.at < point.at);
            match history.get_mut(i) {
                Some(same) if same.at == point.at => *same = *point,
                _ => history.insert(i, *point),
            }
        }
        let start = prior.first().unwrap_or(first).at;
        Changes {
            history,
            cursor: format!("{view}.{}", settled.at),
            keep: from.map(|from| (recovered.map_or(start, |p| start.min(p.at)), from)),
        }
    }
}

#[test]
fn a_shorter_interval_allows_the_previous_wait_once() {
    let mut history = History::default();
    let sample = Sample::default();
    history.record(0, &sample, 60);
    history.record(40_000, &sample, 3);
    assert!(!history.snapshot().last().unwrap().gap);
    history.record(80_000, &sample, 3);
    assert!(history.snapshot().last().unwrap().gap);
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

#[test]
fn dashboards_extend_their_history_to_exactly_the_current_snapshot() {
    #[derive(Default)]
    struct Dashboard {
        cursor: String,
        points: Vec<Point>,
    }
    impl Dashboard {
        // Mirrors fetchStatus in app.js. Returns the readings sent, or None
        // if they replaced everything.
        fn refresh(&mut self, history: &History) -> Option<usize> {
            let changes = history.since(&self.cursor);
            let sent = changes.history.len();
            match changes.keep {
                Some((start, end)) => self.points.retain(|p| p.at >= start && p.at < end),
                None => self.points.clear(),
            }
            self.points.extend(changes.history);
            self.cursor = changes.cursor;
            assert_eq!(
                serde_json::to_string(&self.points).unwrap(),
                serde_json::to_string(&history.snapshot()).unwrap()
            );
            changes.keep.map(|_| sent)
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let config = crate::config::parse(
        include_str!("../config.example.yaml"),
        &crate::config::Secrets::test(),
    )
    .unwrap();
    // Call push instead of record, so that the writer thread stays idle and
    // the test decides when archived readings appear.
    let archive = Archive::open(&dir.path().join("test.yaml"), &config).unwrap();
    let point = |at, power| Point {
        at,
        power,
        battery: Some(90.0),
        load: None,
        gap: false,
        update: None,
        monitor_only: false,
    };
    let online = |at| point(at, Power::Online);
    let start = 10 * DAY;
    let mut history = archive.restore();
    let mut tabs: [Dashboard; 3] = Default::default();
    for tab in &mut tabs {
        assert_eq!(tab.refresh(&history), None);
    }
    history.push(online(start));
    for tab in &mut tabs {
        assert_eq!(tab.refresh(&history), None);
    }
    // Every poll replaces the latest reading or settles it.
    let mut now = start;
    for n in 1..100 {
        now += 5000;
        history.push(point(
            now,
            if n % 9 == 0 {
                Power::OnBattery
            } else {
                Power::Online
            },
        ));
        assert!(tabs[0].refresh(&history).unwrap() <= 3);
        if n % 13 == 0 {
            assert!(tabs[1].refresh(&history).is_some());
        }
    }

    // Archived readings arrive late. A retry can include some live ones.
    let prior = (1..288).map(|n| online(start - 2 * DAY + n * 600_000));
    let live = [online(start), online(start + 10_000)];
    assert!(archive.prior.set(prior.chain(live).collect()).is_ok());
    assert_eq!(tabs[0].refresh(&history), None);
    assert!(tabs[0].points[0].at < start);
    assert_eq!(tabs[0].refresh(&history), Some(1));

    // The writer marks an update on a reading that the cache compressed away.
    let mut update = online(start + 10_000);
    update.update = Some(start);
    assert!(
        archive
            .recovered
            .set((archive.source.clone(), update))
            .is_ok()
    );
    assert_eq!(tabs[0].refresh(&history), None);
    assert!(tabs[0].points.iter().any(|p| p.update.is_some()));
    assert_eq!(tabs[0].refresh(&history), Some(1));

    // Old readings leave as the window moves past the archived ones, the
    // marker and the live ones. One earlier reading stays.
    for n in 1..300 {
        now += 600_000;
        history.push(online(now));
        let sent = tabs[0].refresh(&history);
        // The marker leaving the window is the only full reply.
        assert_eq!(sent.is_none(), n == 144, "{n}");
        if n % 50 == 0 {
            tabs[1].refresh(&history);
        }
    }
    assert_eq!(tabs[0].points.len(), 146);
    // The third dashboard slept through all of it.
    assert_eq!(tabs[2].refresh(&history), None);

    // The clock moves back, then passes the old cursor before the next refresh.
    history.push(online(now - 3_600_000));
    assert_eq!(tabs[0].refresh(&history), None);
    for n in 0..200 {
        history.push(online(now - 3_600_000 + n * 30_000));
    }
    for tab in &mut tabs[1..] {
        assert_eq!(tab.refresh(&history), None);
    }
    assert!(tabs[0].refresh(&history).is_some());

    // The UPS source changes, or the monitor restarts, at the same times.
    let mut other = archive.restore();
    other.push(online(now));
    other.push(online(now + 30_000));
    assert_eq!(tabs[0].refresh(&other), None);
    assert_eq!(tabs[0].refresh(&history), None);
    for cursor in ["", ".", "0", "x.1", &tabs[0].cursor.replace('.', ".x")] {
        assert!(history.since(cursor).keep.is_none(), "{cursor}");
    }

    // A saved rule keeps the readings, and so the cursor. Without the
    // archive its readings go away.
    let mut history = std::mem::take(&mut history);
    assert!(tabs[0].refresh(&history).is_some());
    history.stop_recording();
    assert_eq!(tabs[0].refresh(&history), None);

    // A full cache drops readings that are still in the window.
    for n in 0..LIMIT as i64 + 5 {
        history.push(point(
            now + DAY + n,
            if n % 2 == 0 {
                Power::Online
            } else {
                Power::OnBattery
            },
        ));
    }
    assert_eq!(tabs[0].refresh(&history), None);
    history.push(point(now + DAY + LIMIT as i64 + 5, Power::OnBattery));
    assert_eq!(tabs[0].refresh(&history), None);
}

type Prior = Arc<OnceLock<Vec<Point>>>;
struct Write {
    point: Point,
    prior: Option<Prior>,
}

enum Job {
    Sample(String, Write),
    Prune,
    Flush(String, Point, mpsc::Sender<bool>),
}

const BACKLOG: usize = 256;
type Backlog = VecDeque<(String, Write)>;

// Try draining the full buffer before discarding anything. During longer
// outages keep the first post-update reading and the most recent readings.
fn trim_backlog(queue: &mut Backlog, missing: &mut std::collections::HashSet<String>) {
    if queue.len() > BACKLOG {
        // Keep the earliest PC reading, even if a monitor reported first.
        let index = usize::from(!queue[0].1.point.monitor_only);
        let (source, _) = queue.remove(index).unwrap();
        if let Some((_, next)) = queue
            .iter_mut()
            .skip(index)
            .find(|(name, _)| *name == source)
        {
            next.point.gap = true;
        } else {
            missing.insert(source);
        }
    }
}

#[test]
fn backlog_preserves_the_first_pc_reading_and_marks_each_dropped_source() {
    let mut queue = Backlog::new();
    let mut missing = std::collections::HashSet::new();
    for at in 0..BACKLOG + 3 {
        let monitor_only = at % 2 == 0;
        let source = if monitor_only { "rack" } else { "pc" };
        let point = Point {
            at: at as i64,
            power: Power::Online,
            battery: None,
            load: None,
            gap: false,
            update: None,
            monitor_only,
        };
        queue.push_back((source.to_owned(), Write { point, prior: None }));
        trim_backlog(&mut queue, &mut missing);
    }
    assert_eq!(queue.len(), BACKLOG);
    assert_eq!(queue[0].1.point.at, 1);
    assert!(!queue[0].1.point.gap);
    assert_eq!(queue[1].1.point.at, 4);
    assert!(queue[1].1.point.gap);
    assert_eq!(queue[2].1.point.at, 5);
    assert!(queue[2].1.point.gap);
    assert!(!queue[3].1.point.gap);
}

fn persisted(db: &Connection, source: &str, expected: &Point) -> bool {
    db.query_row(
        "SELECT point FROM samples WHERE source=?1 AND at=?2",
        params![source, expected.at],
        |row| row.get::<_, String>(0),
    )
    .ok()
    .and_then(|raw| serde_json::from_str::<Point>(&raw).ok())
    .is_some_and(|saved| {
        saved.at == expected.at
            && saved.power == expected.power
            && expected
                .update
                .is_none_or(|start| saved.gap && saved.update == Some(start))
    })
}

#[derive(Clone)]
pub struct Archive {
    path: PathBuf,
    writer: SyncSender<Job>,
    prior: Prior,
    source: String,
    days: Arc<AtomicU32>,
    retention_deferred: bool,
    healthy: Arc<AtomicBool>,
    dropped: bool,
    recovered: Arc<OnceLock<(String, Point)>>,
}

pub fn same_source(a: &Config, b: &Config) -> bool {
    a.nut.source() == b.nut.source()
}

// Retry from the writer thread so filesystem contention cannot block UPS
// polling. The timeline index makes the first post-update reading stable
// across retries, source changes and a crash between commit and removal.
fn recover_update(
    db: &Connection,
    marker: &Path,
    recovered: &OnceLock<(String, Point)>,
) -> anyhow::Result<()> {
    let raw = match std::fs::read_to_string(marker) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    let start: i64 = raw.trim().parse()?;
    let (source, data): (String, String) = db.query_row(
        // The final outgoing reading can share the marker's millisecond.
        // Only the PC poller participates in the update checkpoint.
        "SELECT source,point FROM samples WHERE at>?1
         AND json_extract(point,'$.monitor_only') IS NOT 1 ORDER BY at,source LIMIT 1",
        [start],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let mut point: Point = serde_json::from_str(&data)?;
    if point.update != Some(start) {
        anyhow::ensure!(
            point.update.is_none(),
            "Another update already covers this reading"
        );
        point.gap = true;
        point.update = Some(start);
        db.execute(
            "UPDATE samples SET point=?1 WHERE source=?2 AND at=?3",
            params![serde_json::to_string(&point)?, source, point.at],
        )?;
    }
    anyhow::ensure!(
        point.gap && persisted(db, &source, &point),
        "Missing update gap"
    );
    let _ = recovered.set((source, point));
    if std::fs::read_to_string(marker)? == raw {
        std::fs::remove_file(marker)?;
    }
    Ok(())
}

// Version zero is the unversioned format shipped from the first release.
// Both the staged check and the writer must reject an incompatible archive
// before changing journal mode, creating indexes or running retention.
fn check_schema(db: &Connection) -> anyhow::Result<()> {
    let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    anyhow::ensure!(
        version == 0,
        crate::Preflight("Unsupported history database version")
    );
    // v0.2.222 still inserts by position. Extra unique constraints can
    // make its INSERT OR REPLACE delete an unrelated earlier sample.
    let compatible: bool = db.query_row(
        "SELECT NOT EXISTS (SELECT 1 FROM sqlite_schema)
         OR (SELECT count(*) = 3 AND sum(
            (cid=0 AND name='source' AND type='TEXT' AND pk=1) OR
            (cid=1 AND name='at' AND type='INTEGER' AND pk=2) OR
            (cid=2 AND name='point' AND type='TEXT' AND pk=0)
         ) = 3 FROM pragma_table_xinfo('samples'))
         AND NOT EXISTS (SELECT 1 FROM pragma_index_list('samples')
                         WHERE [unique] AND origin != 'pk')",
        [],
        |r| r.get(0),
    )?;
    anyhow::ensure!(
        compatible,
        crate::Preflight("Unsupported history database layout")
    );
    Ok(())
}

pub fn check(path: &Path) -> anyhow::Result<()> {
    let file = path.with_added_extension("sqlite3");
    if file.try_exists()? {
        let db = Connection::open_with_flags(file, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        check_schema(&db)?;
    }
    Ok(())
}

impl Archive {
    pub fn open(path: &Path, config: &Config) -> anyhow::Result<Self> {
        let marker = path.with_added_extension("update");
        // Only consume an incoming marker. An outgoing handoff writes
        // its marker while this process may still have queued samples.
        let mut pending_marker = marker.try_exists().unwrap_or(true);
        let recovered = Arc::new(OnceLock::new());
        let published = recovered.clone();
        let path = path.with_added_extension("sqlite3");
        let open_path = path.clone();
        let open = move || -> anyhow::Result<Connection> {
            let db = Connection::open(&open_path)?;
            db.busy_timeout(std::time::Duration::from_millis(250))?;
            check_schema(&db)?;
            // Loading the overview would fill the default 2 MB page cache for
            // good. An insert needs about ten 4 KB pages, even after 90 days.
            db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA cache_size=-128;
              CREATE TABLE IF NOT EXISTS samples(source TEXT, at INTEGER, point TEXT NOT NULL, PRIMARY KEY(source,at)) WITHOUT ROWID;
              CREATE INDEX IF NOT EXISTS timeline ON samples(at);")?;
            Ok(db)
        };
        let healthy = Arc::new(AtomicBool::new(false));
        let health = healthy.clone();
        let (writer, rx) = mpsc::sync_channel::<Job>(256);
        let days = Arc::new(AtomicU32::new(config.history_days));
        let retention = days.clone();
        let dir = path.parent().unwrap().to_owned();
        std::thread::Builder::new()
            .name("history".into())
            .spawn(move || {
                // Keep all SQLite work off the UPS polling thread.
                let mut connection = None;
                let mut prune_at = 0;
                let mut reported_marker = false;
                let mut missing = std::collections::HashSet::new();
                let mut pending = VecDeque::new();
                let mut reported_failure = false;
                let mut reported_cleanup = false;
                for job in rx {
                    let prune = matches!(job, Job::Prune);
                    let mut ack = None;
                    match job {
                        Job::Flush(source, point, tx) => ack = Some((source, point, tx)),
                        Job::Prune => {}
                        Job::Sample(source, mut entry) => {
                            entry.point.gap |= missing.remove(&source);
                            pending.push_back((source, entry));
                        }
                    }
                    if connection.is_none() {
                        connection = open()
                            .inspect_err(|e| {
                                if !reported_failure {
                                    let reason = e.downcast_ref::<crate::Preflight>().map_or(
                                        "History unavailable. Retrying on the next poll.",
                                        |e| e.0,
                                    );
                                    crate::log::record(&dir, reason);
                                    reported_failure = true;
                                }
                            })
                            .ok();
                    }
                    let Some(db) = connection.as_ref() else {
                        trim_backlog(&mut pending, &mut missing);
                        health.store(false, Ordering::Relaxed);
                        if let Some((_, _, tx)) = ack {
                            let _ = tx.send(false);
                        }
                        continue;
                    };
                    let now = chrono::Utc::now().timestamp_millis();
                    let days = retention.load(Ordering::Relaxed);
                    let cutoff = now - DAY * i64::from(days);
                    if now >= prune_at || prune {
                        if days > 0
                            && db
                                .execute("DELETE FROM samples WHERE at < ?1", [cutoff])
                                .is_err()
                        {
                            if !reported_cleanup {
                                crate::log::record(
                                    &dir,
                                    "History cleanup failed. Retrying on next poll.",
                                );
                                reported_cleanup = true;
                            }
                            prune_at = 0;
                        } else {
                            if reported_cleanup && days > 0 {
                                crate::log::record(&dir, "History cleanup resumed");
                            }
                            reported_cleanup = false;
                            prune_at = now + 3600000;
                        }
                    }
                    while let Some((source, Write { point, prior })) = pending.front() {
                        if days > 0 && point.at < cutoff {
                            pending.pop_front();
                            continue;
                        }
                        if let Some(cache) = prior
                            && cache.get().is_none()
                            && let Ok(points) = recent(db, source, point.at.saturating_sub(1))
                        {
                            let _ = cache.set(points.snapshot());
                        }
                        let saved = db
                            .prepare_cached(
                                "INSERT INTO samples(source,at,point) VALUES (?1,?2,?3)
                                 ON CONFLICT(source,at) DO UPDATE SET point=excluded.point",
                            )
                            .and_then(|mut insert| {
                                insert.execute(params![
                                    source,
                                    point.at,
                                    serde_json::to_string(point).unwrap()
                                ])
                            })
                            .is_ok();
                        if saved && pending_marker && !point.monitor_only {
                            match recover_update(db, &marker, &published) {
                                Ok(()) => pending_marker = false,
                                Err(e) if !reported_marker => {
                                    reported_marker = true;
                                    crate::log::record(
                                        &dir,
                                        format_args!("Retrying update history recovery: {e}"),
                                    );
                                }
                                Err(_) => {}
                            }
                        }
                        if saved {
                            pending.pop_front();
                            health.store(pending.is_empty(), Ordering::Relaxed);
                            if reported_failure {
                                crate::log::record(&dir, "History recording resumed");
                                reported_failure = false;
                            }
                        } else {
                            health.store(false, Ordering::Relaxed);
                            if !reported_failure {
                                crate::log::record(&dir, "History write failed");
                                reported_failure = true;
                            }
                            trim_backlog(&mut pending, &mut missing);
                            connection = None;
                            break;
                        }
                    }
                    if let Some((source, point, tx)) = ack {
                        // Verify the exact source, timestamp and power state that
                        // authorized this update, not just an empty queue.
                        let saved = pending.is_empty()
                            && connection.as_ref().is_some_and(|db| {
                                if !persisted(db, &source, &point) {
                                    return false;
                                }
                                // A transient marker lock can outlast the insert.
                                // Retry on checkpoints even with a 60 s poll interval.
                                if pending_marker && !point.monitor_only {
                                    pending_marker =
                                        recover_update(db, &marker, &published).is_err();
                                }
                                !pending_marker
                            });
                        let _ = tx.send(saved);
                    }
                }
            })?;
        Ok(Self {
            path,
            writer,
            source: config.nut.source(),
            days,
            retention_deferred: false,
            healthy,
            dropped: false,
            prior: Arc::default(),
            recovered,
        })
    }

    pub fn available(&self) -> bool {
        self.healthy.load(Ordering::Relaxed)
    }
    fn send(&mut self, mut point: Point) {
        let dropping = std::mem::take(&mut self.dropped);
        point.gap |= dropping;
        if self
            .writer
            .try_send(Job::Sample(
                self.source.clone(),
                Write {
                    point,
                    prior: self.prior.get().is_none().then(|| self.prior.clone()),
                },
            ))
            .is_err()
        {
            self.dropped = true;
            self.healthy.store(false, Ordering::Relaxed);
            if !dropping {
                crate::log::record(self.path.parent().unwrap(), "History queue full");
            }
        }
    }
    // Called before starting any poller. A rejected candidate must not
    // prune old readings under a new version's retention policy.
    pub fn defer_retention(&mut self) {
        self.retention_deferred = true;
        self.days.store(0, Ordering::Relaxed);
    }

    #[cfg(any(windows, test))]
    pub fn update_recorded(&self) -> bool {
        self.recovered.get().is_some()
    }

    pub fn resume_retention(&mut self, config: &Config) {
        self.retention_deferred = false;
        self.configure(config);
    }

    pub fn configure(&mut self, config: &Config) {
        if self.source != config.nut.source() {
            self.source = config.nut.source();
            self.prior = Arc::default();
        }
        if !self.retention_deferred
            && self.days.swap(config.history_days, Ordering::Relaxed) != config.history_days
        {
            let _ = self.writer.try_send(Job::Prune);
        }
    }
    fn reader(&self) -> rusqlite::Result<Connection> {
        use rusqlite::OpenFlags;
        let db = Connection::open_with_flags(
            &self.path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        // Each request scans once and closes. The default cache would keep 2 MB of pages.
        db.execute_batch("PRAGMA cache_size=-64")?;
        Ok(db)
    }

    pub fn restore(&self) -> History {
        History {
            archive: Some(self.clone()),
            ..Default::default()
        }
    }

    #[cfg(test)]
    fn recent(&self) -> anyhow::Result<History> {
        recent(
            &self.reader()?,
            &self.source,
            chrono::Utc::now().timestamp_millis(),
        )
    }

    // Serialize typed rows on the reader thread. Missing metrics stay null and
    // unknown database fields never reach the browser.
    pub fn page(&self, request: Page) -> anyhow::Result<String> {
        let db = self.reader()?;
        let name = request.source.unwrap_or_else(|| self.source.clone());
        let now = chrono::Utc::now().timestamp_millis();
        let end = request.end.unwrap_or(now).clamp(0, now);
        if let Some(minutes) = request.calendar {
            return calendar(&db, &name, end, minutes);
        }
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
        let span = i64::from(
            request
                .timeline
                .or(request.minutes)
                .unwrap_or(360)
                .clamp(1, 1440),
        ) * 60_000;
        let start = end - span;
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
        #[derive(Serialize)]
        struct Response {
            start: i64,
            end: i64,
            older: Option<i64>,
            newer: Option<i64>,
            continues: bool,
            source: String,
            sources: Vec<String>,
            history: Vec<Point>,
        }
        let mut history = Vec::new();
        // The next poll can confirm coverage to the right edge of a short
        // window. Never include that reading or its transitions in this page.
        let mut continues = false;
        query(&db, &name, start, newer.unwrap_or(end), |point| {
            if point.at > end {
                continues = !point.gap;
            } else if request.timeline.is_some() {
                push_transition(&mut history, point);
            } else {
                history.push(point);
            }
        })?;
        Ok(serde_json::to_string(&Response {
            start,
            end,
            older,
            newer: newer.map(|at| at.saturating_add(span).min(now)),
            continues,
            source: name,
            sources,
            history,
        })?)
    }
}
// The calendar has about 30 pixels per day. Summarize up to a week
// in quarter-hour cells, even if a device changes state every second.
// Show confirmed intervals and isolated readings. Outages outrank recoveries.
fn calendar(db: &Connection, name: &str, end: i64, minutes: u16) -> anyhow::Result<String> {
    const CELL: i64 = 15 * 60_000;
    let start = end - i64::from(minutes.clamp(1, 7 * 1440)) * 60_000;
    // Local midnight falls on a quarter-hour boundary even in Kathmandu.
    let origin = start.div_euclid(CELL) * CELL;
    let mut cells = vec![None; ((end - origin + CELL - 1) / CELL) as usize];
    let mut earlier = false;
    let priority = |power| match power {
        Power::Online => 1,
        Power::Calibrating => 2,
        Power::Unknown => 3,
        Power::OnBattery | Power::LowBattery | Power::ForcedShutdown => 4,
    };
    // A poll after the requested window can confirm that a state crossed
    // its right boundary. The poll itself is outside the summary.
    let through = db.query_row(
        "SELECT COALESCE(min(at),?2) FROM samples WHERE source=?1 AND at>=?2",
        params![name, end],
        |r| r.get(0),
    )?;
    let mut mark = |point: Point, until: i64| {
        let from = point.at.max(start);
        let to = until.min(end);
        if from >= to {
            return;
        }
        let first = ((from - origin) / CELL) as usize;
        let last = ((to - 1 - origin) / CELL) as usize;
        for cell in &mut cells[first..=last] {
            if cell.is_none_or(|old| priority(point.power) > priority(old)) {
                *cell = Some(point.power);
            }
        }
    };
    let mut previous: Option<Point> = None;
    query(db, name, start, through, |point| {
        if let Some(last) = previous {
            // A gap ends coverage at the previous reading.
            mark(last, if point.gap { last.at + 1 } else { point.at });
        }
        earlier |= point.at < start;
        previous = (point.at < end).then_some(point);
    })?;
    if let Some(last) = previous {
        mark(last, last.at + 1);
    }
    Ok(
        serde_json::json!({"start":origin, "cell_ms":CELL, "cells":cells, "earlier":earlier})
            .to_string(),
    )
}

#[test]
fn calendar_preserves_brief_outages_and_empty_cells() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE samples(source TEXT, at INTEGER, point TEXT);")
        .unwrap();
    for (at, power) in [
        (1, "online"),
        (1001, "online"),
        (1002, "on_battery"),
        (1003, "online"),
        (3_601_000, "unknown"),
    ] {
        db.execute(
            "INSERT INTO samples VALUES ('office',?1,?2)",
            params![
                at,
                serde_json::json!({"at":at,"power":power,"gap":power == "unknown"}).to_string()
            ],
        )
        .unwrap();
    }
    let result: serde_json::Value =
        serde_json::from_str(&calendar(&db, "office", 5_401_000, 90).unwrap()).unwrap();
    assert_eq!(
        result["cells"],
        serde_json::json!(["on_battery", null, null, null, "unknown", null, null])
    );
    assert_eq!(result["earlier"], true);
}

#[test]
fn calendar_follows_an_outage_across_midnight_only_until_confirmed_recovery() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE samples(source TEXT, at INTEGER, point TEXT);")
        .unwrap();
    for (at, power, gap) in [
        (DAY - 5000, "on_battery", false),
        (DAY + 55_000, "online", false),
        (2 * DAY - 5000, "on_battery", true),
        (2 * DAY + 55_000, "online", true),
    ] {
        db.execute(
            "INSERT INTO samples VALUES ('office',?1,?2)",
            params![
                at,
                serde_json::json!({"at":at,"power":power,"gap":gap}).to_string()
            ],
        )
        .unwrap();
    }
    let cells = |end, minutes| {
        let result: serde_json::Value =
            serde_json::from_str(&calendar(&db, "office", end, minutes).unwrap()).unwrap();
        result["cells"].clone()
    };
    assert_eq!(
        cells(DAY + 60_000, 2),
        serde_json::json!(["on_battery", "on_battery"])
    );
    assert_eq!(cells(DAY + 60_000, 1), serde_json::json!(["on_battery"]));
    assert_eq!(
        cells(DAY + 10_000, 1),
        serde_json::json!(["on_battery", "on_battery"])
    );
    assert_eq!(
        cells(2 * DAY + 60_000, 2),
        serde_json::json!(["on_battery", "online"])
    );
}

// Preserve the first and last samples of each uninterrupted power state.
// The last sample bounds the observed span when polling stops or a gap follows.
fn push_transition(history: &mut Vec<Point>, point: Point) {
    if let [.., previous, last] = history.as_slice()
        && !point.gap
        && !last.gap
        && previous.power == last.power
        && last.power == point.power
    {
        history.pop();
    }
    history.push(point);
}

#[test]
fn timeline_keeps_both_sides_of_gaps_and_changes() {
    let mut history = Vec::new();
    for at in 1..=10 {
        push_transition(
            &mut history,
            Point {
                at,
                power: if at < 7 {
                    Power::Online
                } else {
                    Power::OnBattery
                },
                battery: None,
                load: None,
                gap: at == 4,
                update: None,
                monitor_only: false,
            },
        );
    }
    assert_eq!(
        history.iter().map(|p| p.at).collect::<Vec<_>>(),
        [1, 3, 4, 6, 7, 10]
    );
}

fn recent(db: &Connection, name: &str, end: i64) -> anyhow::Result<History> {
    let mut history = History::default();
    query(db, name, end - DAY, end, |point| history.push(point))?;
    Ok(history)
}

fn query(
    db: &Connection,
    name: &str,
    start: i64,
    end: i64,
    mut each: impl FnMut(Point),
) -> anyhow::Result<()> {
    // One preceding sample distinguishes a continuing outage from a new event.
    let mut stmt=db.prepare("SELECT point,at FROM samples WHERE source=?1 AND at BETWEEN COALESCE((SELECT max(at) FROM samples WHERE source=?1 AND at<?2),?2) AND ?3 ORDER BY at")?;
    let mut rows = stmt.query(params![name, start, end])?;
    let mut gap = false;
    while let Some(row) = rows.next()? {
        let json = row.get_ref(0)?.as_str()?;
        if let Ok(mut point) = serde_json::from_str::<Point>(json)
            && point.at == row.get::<_, i64>(1)?
        {
            point.gap |= gap;
            each(point);
            gap = false;
        } else {
            // Do not draw a continuous power state through a corrupt sample.
            gap = true;
            if let Some(path) = db.path().and_then(|s| Path::new(s).parent()) {
                crate::log::record(path, "Skipping malformed history row");
            }
        }
    }
    Ok(())
}

#[derive(Deserialize)]
pub struct Page {
    pub calendar: Option<u16>,
    pub end: Option<i64>,
    pub source: Option<String>,
    // A timeline needs power transitions only, for the requested number of minutes.
    pub timeline: Option<u16>,
    // The selected UPS needs all readings, including steady power.
    pub minutes: Option<u16>,
}

// Wait for the FIFO writer to process earlier jobs, including pruning and
// marker recovery, before inspecting SQLite. Keep a bound for a stuck writer.
#[cfg(test)]
fn checkpoint(history: &History) -> bool {
    history
        .checkpoint()
        .unwrap()
        .1
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("History writer did not acknowledge the checkpoint")
}

#[test]
fn incompatible_archives_are_rejected_before_retention_or_writes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.yaml");
    let file = path.with_added_extension("sqlite3");
    let config = crate::config::parse(
        include_str!("../config.example.yaml"),
        &crate::config::Secrets::test(),
    )
    .unwrap();
    check(&path).unwrap();
    assert!(!file.exists());
    for change in [
        "PRAGMA user_version=1",
        "ALTER TABLE samples ADD COLUMN extra INTEGER",
        "CREATE UNIQUE INDEX one_per_ups ON samples(source)",
    ] {
        let db = Connection::open(&file).unwrap();
        db.execute_batch("CREATE TABLE samples(source TEXT, at INTEGER, point TEXT NOT NULL, PRIMARY KEY(source,at)) WITHOUT ROWID;
            INSERT INTO samples VALUES ('original',1,'old');").unwrap();
        db.execute_batch(change).unwrap();
        drop(db);
        let original = std::fs::read(&file).unwrap();
        assert!(check(&path).is_err());
        let archive = Archive::open(&path, &config).unwrap();
        let mut history = archive.restore();
        history.record(chrono::Utc::now().timestamp_millis(), &Sample::default(), 1);
        assert!(!checkpoint(&history));
        assert_eq!(std::fs::read(&file).unwrap(), original);
        std::fs::remove_file(&file).unwrap();
    }
}

#[test]
fn update_gap_must_survive_the_write() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("test.update");
    std::fs::write(&marker, "1").unwrap();
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(r#"CREATE TABLE samples(source TEXT, at INTEGER, point TEXT NOT NULL, PRIMARY KEY(source,at)) WITHOUT ROWID;
        INSERT INTO samples VALUES ('pc',2,'{"at":2,"power":"online","gap":false}');
        CREATE TRIGGER revert AFTER UPDATE ON samples WHEN old.point != new.point BEGIN
            UPDATE samples SET point=old.point WHERE at=old.at AND source=old.source;
        END;"#).unwrap();
    let recovered = OnceLock::new();
    assert!(recover_update(&db, &marker, &recovered).is_err());
    assert!(marker.exists() && recovered.get().is_none());
    db.execute_batch("DROP TRIGGER revert").unwrap();
    recover_update(&db, &marker, &recovered).unwrap();
    assert!(!marker.exists() && recovered.get().unwrap().1.gap);
}

#[test]
fn update_defers_retention_until_accepted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.yaml");
    let mut config = crate::config::parse(
        include_str!("../config.example.yaml"),
        &crate::config::Secrets::test(),
    )
    .unwrap();
    config.history_days = 1;
    let mut archive = Archive::open(&path, &config).unwrap();
    archive.defer_retention();
    let mut history = archive.restore();
    let now = chrono::Utc::now().timestamp_millis();
    history.record(now - 2 * DAY, &Sample::default(), 1);
    assert!(checkpoint(&history));
    check(&path).unwrap();
    let count = || {
        archive
            .reader()
            .unwrap()
            .query_row("SELECT count(*) FROM samples", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    assert_eq!(count(), 1);
    assert!(!archive.update_recorded());
    // After helper loss a dashboard save must not restart pruning.
    archive.configure(&config);
    assert!(checkpoint(&history));
    archive.resume_retention(&config);
    history.record(now, &Sample::default(), 1);
    assert!(checkpoint(&history));
    assert_eq!(
        archive
            .reader()
            .unwrap()
            .query_row("SELECT min(at) FROM samples", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        now
    );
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
    let original = crate::config::parse(
        include_str!("../config.example.yaml"),
        &crate::config::Secrets::test(),
    )
    .unwrap();
    config.nut.authenticate = !config.nut.authenticate;
    assert!(same_source(&original, &config));
    let now = chrono::Utc::now().timestamp_millis();
    let marker = path.with_added_extension("update");
    std::fs::write(&marker, (now - 3000).to_string()).unwrap();
    let mut archive = Archive::open(&path, &config).unwrap();
    let mut history = archive.restore();
    let sample = Sample {
        power: Power::Online,
        ..Default::default()
    };
    history.record(now - 2 * DAY, &sample, 5);
    history.record(now - 3000, &sample, 5);
    let mut rack = config.nut.clone();
    rack.ups = "rack".into();
    History::for_monitor(Some(&archive), &rack).record(now - 1000, &sample, 5);
    assert!(!history.recorded_after(now - 3000));
    history.record(now, &sample, 5);
    assert!(history.recorded_after(now - 3000));
    let count = |expected: i64| {
        assert!(checkpoint(&history));
        let n: i64 = Connection::open(path.with_added_extension("sqlite3"))
            .unwrap()
            .query_row("SELECT count(*) FROM samples", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, expected);
        assert!(!marker.exists());
    };
    count(4);
    let page = archive
        .page(Page {
            calendar: None,
            end: None,
            timeline: None,
            minutes: None,
            source: None,
        })
        .unwrap();
    let page: serde_json::Value = serde_json::from_str(&page).unwrap();
    assert_eq!(page["older"], now - 2 * DAY);
    let rack_page = archive
        .page(Page {
            calendar: None,
            end: None,
            timeline: None,
            minutes: None,
            source: Some(rack.source()),
        })
        .unwrap();
    let rack_page: serde_json::Value = serde_json::from_str(&rack_page).unwrap();
    assert_eq!(rack_page["history"][0]["at"], now - 1000);
    assert!(rack_page["history"][0]["update"].is_null());
    assert_eq!(
        archive.recent().unwrap().snapshot().last().unwrap().update,
        Some(now - 3000)
    );
    config.nut.ups = "different".into();
    assert!(!same_source(&original, &config));
    config.history_days = 1;
    archive.configure(&config);
    count(3);
    assert!(archive.recent().unwrap().snapshot().is_empty());
}

#[test]
fn page_stays_valid_json_when_rows_are_malformed_or_missing() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = crate::config::parse(
        include_str!("../config.example.yaml"),
        &crate::config::Secrets::test(),
    )
    .unwrap();
    config.history_days = 0;
    let archive = Archive::open(&dir.path().join("test.yaml"), &config).unwrap();
    let db = Connection::open(&archive.path).unwrap();
    db.execute_batch("CREATE TABLE samples(source TEXT, at INTEGER, point TEXT NOT NULL, PRIMARY KEY(source,at)) WITHOUT ROWID;").unwrap();
    let good = r#"{"at":1,"power":"online","battery":97.5,"load":null,"gap":false,"update":null}"#;
    for (at, row) in [
        (
            1,
            r#"{"at":1,"power":"online","battery":97.5,"gap":false,"extra":42}"#,
        ),
        (2, "{"),
        (
            3,
            r#"{"at":3,"power":"online","battery":"<b>","gap":false}"#,
        ),
    ] {
        db.execute(
            "INSERT INTO samples VALUES (?1,?2,?3)",
            params![archive.source, at, row],
        )
        .unwrap();
    }
    let page = |source: &str| -> serde_json::Value {
        let request = Page {
            calendar: None,
            end: Some(10),
            timeline: None,
            minutes: None,
            source: Some(source.into()),
        };
        serde_json::from_str(&archive.page(request).unwrap()).unwrap()
    };
    let good: serde_json::Value = serde_json::from_str(good).unwrap();
    assert_eq!(page(&archive.source)["history"], serde_json::json!([good]));
    let empty = page("\"quoted\"");
    assert_eq!(empty["history"], serde_json::json!([]));
    assert_eq!(empty["source"], "\"quoted\"");
    assert_eq!(empty["sources"], serde_json::json!([archive.source]));

    db.execute(
        "INSERT INTO samples VALUES (?1,4,?2)",
        params![archive.source, r#"{"at":4,"power":"online","gap":false}"#],
    )
    .unwrap();
    db.execute(
        "INSERT INTO samples VALUES (?1,12,?2)",
        params![
            archive.source,
            r#"{"at":12,"power":"on_battery","gap":false}"#
        ],
    )
    .unwrap();
    let request = Page {
        calendar: None,
        end: Some(10),
        timeline: Some(15),
        minutes: None,
        source: None,
    };
    let timeline: serde_json::Value =
        serde_json::from_str(&archive.page(request).unwrap()).unwrap();
    assert_eq!(timeline["start"], 10 - 15 * 60_000);
    assert_eq!(timeline["history"][1]["gap"], true);
    assert_eq!(timeline["continues"], true);
    assert_eq!(timeline["history"].as_array().unwrap().len(), 2);
    db.execute(
        "UPDATE samples SET point=?1 WHERE at=12",
        [r#"{"at":12,"power":"on_battery","gap":true}"#],
    )
    .unwrap();
    assert_eq!(page(&archive.source)["continues"], false);
    let raw = archive
        .page(Page {
            calendar: None,
            end: Some(10),
            minutes: Some(15),
            timeline: None,
            source: None,
        })
        .unwrap();
    let readings: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(readings["start"], timeline["start"]);
    assert_eq!(readings["history"], page(&config.nut.source())["history"]);
}

#[test]
fn restore_failure_preserves_writer() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.yaml");
    let mut config = crate::config::parse(
        include_str!("../config.example.yaml"),
        &crate::config::Secrets::test(),
    )
    .unwrap();
    // Keep the malformed row at timestamp 1 until the restore reads it.
    config.history_days = 0;
    let archive = Archive::open(&path, &config).unwrap();
    let db = Connection::open(&archive.path).unwrap();
    db.execute_batch("CREATE TABLE samples(source TEXT, at INTEGER, point TEXT NOT NULL, PRIMARY KEY(source,at)) WITHOUT ROWID;").unwrap();
    db.execute(
        "INSERT INTO samples VALUES (?1,1,'invalid')",
        [&archive.source],
    )
    .unwrap();
    let mut history = archive.restore();
    history.record(chrono::Utc::now().timestamp_millis(), &Sample::default(), 5);
    assert!(
        checkpoint(&history),
        "No readings persisted after a failed restore"
    );
}

#[test]
fn preserve_update_end_and_power_transitions_across_failed_inserts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.yaml");
    let config = crate::config::parse(
        include_str!("../config.example.yaml"),
        &crate::config::Secrets::test(),
    )
    .unwrap();
    let db_path = path.with_added_extension("sqlite3");
    std::fs::create_dir(&db_path).unwrap();
    let marker = path.with_added_extension("update");
    std::fs::create_dir(&marker).unwrap();
    let archive = Archive::open(&path, &config).unwrap();
    assert!(!archive.available());
    let mut history = archive.restore();
    std::fs::remove_dir(&db_path).unwrap();
    let now = chrono::Utc::now().timestamp_millis();
    history.record(now - 2000, &Sample::default(), 5);
    assert!(!checkpoint(&history)); // Unreadable marker blocks handoff.
    assert!(archive.available());
    let db = Connection::open(&db_path).unwrap();
    db.execute_batch("CREATE TRIGGER test_failure BEFORE INSERT ON samples BEGIN SELECT RAISE(FAIL, 'test'); END;").unwrap();
    std::fs::remove_dir(&marker).unwrap();
    std::fs::write(&marker, (now - 1500).to_string()).unwrap();
    history.record(
        now - 1000,
        &Sample {
            power: Power::LowBattery,
            ..Default::default()
        },
        5,
    );
    let (sequence, blocked) = history.checkpoint().unwrap();
    assert!(
        !blocked
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap()
    );
    assert!(!archive.available());
    assert!(marker.exists());
    db.execute_batch("DROP TRIGGER test_failure;").unwrap();
    assert!(checkpoint(&history));
    assert!(history.unchanged_since(sequence));
    history.record(now, &Sample::default(), 5);
    assert!(!history.unchanged_since(sequence));
    assert!(checkpoint(&history));
    assert!(archive.available());
    let points = archive.recent().unwrap().snapshot();
    assert_eq!(points.len(), 3);
    assert!(points[1].gap);
    assert_eq!(points[1].at, now - 1000);
    assert_eq!(points[1].power, Power::LowBattery);
    assert_eq!(points[1].update, Some(now - 1500));
    assert_eq!(points[2].update, None);
    assert!(!marker.exists());
}

#[test]
fn retry_locked_marker_across_sources_and_replay_only_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.yaml");
    let marker = path.with_added_extension("update");
    let mut config = crate::config::parse(
        include_str!("../config.example.yaml"),
        &crate::config::Secrets::test(),
    )
    .unwrap();
    let now = chrono::Utc::now().timestamp_millis();
    let start = now - 5000;
    // Simulate a temporarily unreadable marker while SQLite remains writable.
    std::fs::create_dir(&marker).unwrap();
    let mut archive = Archive::open(&path, &config).unwrap();
    config.nut.ups = "other".into();
    archive.configure(&config);
    let mut history = archive.restore();
    history.record(now - 3000, &Sample::default(), 1);
    assert!(!checkpoint(&history)); // Marker is still unreadable.
    assert!(archive.available() && !archive.recent().unwrap().snapshot().is_empty());
    std::fs::remove_dir(&marker).unwrap();
    std::fs::write(&marker, start.to_string()).unwrap();
    // No second sample is due before the old desktop helper times out.
    assert!(checkpoint(&history));
    assert!(!marker.exists());
    assert!(archive.update_recorded());
    assert_eq!(history.snapshot()[0].update, Some(start));
    drop(history);
    drop(archive);
    // Simulate a restart after the SQLite commit but before marker cleanup.
    std::fs::write(&marker, start.to_string()).unwrap();
    let archive = Archive::open(&path, &config).unwrap();
    let mut history = archive.restore();
    history.record(now - 1000, &Sample::default(), 1);
    assert!(checkpoint(&history));
    assert!(!marker.exists());
    for points in [history.snapshot(), archive.recent().unwrap().snapshot()] {
        assert_eq!(points.iter().filter(|p| p.update.is_some()).count(), 1);
        assert_eq!(points[0].update, Some(start));
        assert_eq!(points[0].at, now - 3000);
    }
}

#[test]
fn locked_database_does_not_delay_monitoring_or_record_an_outgoing_poll() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("locked.yaml");
    let config = crate::config::parse(
        include_str!("../config.example.yaml"),
        &crate::config::Secrets::test(),
    )
    .unwrap();
    let db = Connection::open(path.with_added_extension("sqlite3")).unwrap();
    db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA locking_mode=EXCLUSIVE; BEGIN EXCLUSIVE;")
        .unwrap();
    let start = std::time::Instant::now();
    let archive = Archive::open(&path, &config).unwrap();
    let mut history = archive.restore();
    let now = chrono::Utc::now().timestamp_millis();
    history.record(now, &Sample::default(), 1);
    assert_eq!(history.snapshot().len(), 1);
    assert!(start.elapsed() < std::time::Duration::from_secs(2));
    drop(db);
    history.record(now + 1000, &Sample::default(), 1);
    history.stop_recording();
    history.record(now + 2000, &Sample::default(), 1);
    // A separate sender's later point is a barrier for the FIFO writer.
    let mut next = archive.restore();
    next.record(now + 3000, &Sample::default(), 1);
    assert!(checkpoint(&next), "History did not recover");
    let rows: i64 = archive
        .reader()
        .unwrap()
        .query_row(
            "SELECT count(*) FROM samples WHERE at>=?1",
            [now + 2000],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(rows, 1);
}

#[test]
fn full_backlog_preserves_mains_recovery_before_acknowledging_handoff() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::config::parse(
        include_str!("../config.example.yaml"),
        &crate::config::Secrets::test(),
    )
    .unwrap();
    let path = dir.path().join("test.yaml");
    let db_path = path.with_added_extension("sqlite3");
    std::fs::create_dir(&db_path).unwrap();
    let archive = Archive::open(&path, &config).unwrap();
    let mut history = archive.restore();
    let now = chrono::Utc::now().timestamp_millis();
    for n in 0..BACKLOG {
        history.record(
            now - ((BACKLOG - n) * 1000) as i64,
            &Sample {
                power: Power::OnBattery,
                ..Default::default()
            },
            1,
        );
        if n % 64 == 63 {
            assert!(!checkpoint(&history));
        }
    }
    std::fs::remove_dir(&db_path).unwrap();
    history.record(
        now,
        &Sample {
            power: Power::Online,
            ..Default::default()
        },
        1,
    );
    assert!(checkpoint(&history));
    let db = Connection::open(&db_path).unwrap();
    let count: i64 = db
        .query_row("SELECT COUNT(*) FROM samples", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, BACKLOG as i64 + 1);
    let last = history.snapshot().pop().unwrap();
    assert!(persisted(&db, &archive.source, &last));
    db.execute("DELETE FROM samples WHERE at=?1", [now])
        .unwrap();
    assert!(!checkpoint(&history));
}

#[test]
fn a_locked_database_logs_each_failure_once() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::config::parse(
        include_str!("../config.example.yaml"),
        &crate::config::Secrets::test(),
    )
    .unwrap();
    let path = dir.path().join("test.yaml");
    // Readers and opening still work, but cleanup and inserts stay locked out.
    let db = Connection::open(path.with_added_extension("sqlite3")).unwrap();
    db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE samples(source TEXT, at INTEGER, point TEXT NOT NULL, PRIMARY KEY(source,at)) WITHOUT ROWID; CREATE INDEX timeline ON samples(at); BEGIN IMMEDIATE;")
        .unwrap();
    let mut history = Archive::open(&path, &config).unwrap().restore();
    let now = chrono::Utc::now().timestamp_millis();
    history.record(now, &Sample::default(), 5);
    assert!(!checkpoint(&history));
    db.execute_batch("COMMIT").unwrap();
    history.record(now + 1, &Sample::default(), 5);
    assert!(checkpoint(&history));

    // Use an undrained queue to force consecutive drops without a timing race.
    let (writer, _reader) = mpsc::sync_channel(1);
    history.archive.as_mut().unwrap().writer = writer;
    for n in 2..6 {
        history.record(now + n, &Sample::default(), 5);
    }
    for _ in 0..150 {
        crate::log::record(dir.path(), "All failures logged");
        let log = std::fs::read_to_string(dir.path().join("monitor.log")).unwrap_or_default();
        if log.contains("All failures logged") {
            for message in [
                "cleanup failed",
                "cleanup resumed",
                "write failed",
                "queue full",
            ] {
                assert_eq!(log.matches(message).count(), 1, "{message}: {log}");
            }
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    panic!("No log");
}
