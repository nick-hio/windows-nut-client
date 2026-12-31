use crate::{
    config::{Config, Nut, PowerAction, Secrets, Shutdown},
    hooks::{Event, Hooks},
    log,
    nut::{self, Power, Sample},
};
use serde::Serialize;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};
use tokio::{
    process::Command,
    time::{Instant, sleep, timeout},
};

#[derive(Clone, Copy, Default, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    #[default]
    Idle,
    Pending,
    AwaitingMetric,
    DryRun,
    Shutdown,
    Sleep,
    Hibernate,
    Sent,
    LocalError,
}

#[derive(Default, Clone, Serialize)]
pub struct Decision {
    pub action: Action,
    pub remaining_seconds: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Urgency {
    Suspend,
    Normal,
    LowBattery,
    ForcedShutdown,
}

impl From<Power> for Urgency {
    fn from(power: Power) -> Self {
        match power {
            Power::LowBattery => Self::LowBattery,
            Power::ForcedShutdown => Self::ForcedShutdown,
            _ => Self::Normal,
        }
    }
}

impl Urgency {
    fn for_sample(rules: &Shutdown, power: Power) -> Self {
        if power == Power::OnBattery && rules.action != PowerAction::Shutdown {
            Self::Suspend
        } else {
            Self::from(power)
        }
    }
    fn suppresses(self, rules: &Shutdown, next: Self) -> bool {
        self >= next || rules.force
    }
}

#[derive(Clone, Copy)]
struct Request {
    level: Urgency,
    checked_backups: bool,
    acquired: SystemTime,
    observed: Instant,
}

#[derive(Clone, Copy)]
struct Countdown {
    start: Instant,
    confirmed: Instant,
    extended_from: Option<Instant>,
}

#[derive(Default)]
struct Thresholds {
    continuous_since: Option<Instant>,
    // Preserve the deadline granted to the user across overlapping timers.
    extended_from: Option<Instant>,
    charge: Option<Countdown>,
    runtime: Option<Countdown>,
    duration: Option<Countdown>,
}

impl Thresholds {
    fn expire(&mut self, now: Instant, continuity: Duration) {
        for timer in [&mut self.charge, &mut self.runtime, &mut self.duration] {
            if timer.is_some_and(|t| now.duration_since(t.confirmed) > continuity) {
                *timer = None;
            }
        }
    }

    fn extend(&mut self, start: Instant) {
        // Bind a new grant to the timers that contributed at the click.
        // A returning grant can affect the shared deadline but must not
        // be copied to timers that joined later.
        let (Some(since), None) = (self.continuous_since, self.extended_from) else {
            return;
        };
        self.extended_from = Some(start);
        for timer in [&mut self.charge, &mut self.runtime, &mut self.duration]
            .into_iter()
            .flatten()
        {
            if timer.confirmed >= since {
                timer.extended_from = Some(start);
            }
        }
    }

    fn end_run(&mut self) {
        self.continuous_since = None;
        self.extended_from = None;
    }

    fn waiting_action(&self) -> Action {
        if self.charge.is_some() || self.runtime.is_some() || self.duration.is_some() {
            Action::AwaitingMetric
        } else {
            Action::Idle
        }
    }

    fn conditions(rules: &Shutdown, state: &Sample, elapsed: u64) -> [Option<bool>; 3] {
        let charge = rules
            .battery_below
            .zip(state.battery_percent)
            .map(|(n, v)| v <= f64::from(n));
        let runtime = rules
            .runtime_below_seconds
            .zip(state.runtime_seconds)
            .map(|(n, v)| v <= n as f64);
        let duration = rules.on_battery_seconds.map(|s| elapsed >= s);
        [charge, runtime, duration]
    }

    fn update(
        &mut self,
        rules: &Shutdown,
        state: &Sample,
        elapsed: u64,
        now: Instant,
    ) -> Option<Instant> {
        let [charge, runtime, duration] = Self::conditions(rules, state, elapsed);
        // A metric owns its history. Never write the shared start back into
        // another metric, even if both qualify on the same poll.
        let mut earliest: Option<Instant> = None;
        for (timer, reading) in [
            (&mut self.charge, charge),
            (&mut self.runtime, runtime),
            (&mut self.duration, duration),
        ] {
            match reading {
                Some(true) => {
                    let active = timer.get_or_insert(Countdown {
                        start: now,
                        confirmed: now,
                        extended_from: None,
                    });
                    active.confirmed = now;
                    self.extended_from = self.extended_from.max(active.extended_from);
                    earliest = Some(earliest.map_or(active.start, |t| t.min(active.start)));
                }
                Some(false) => *timer = None,
                None => {} // Missing metrics retain their own confirmation time.
            }
        }

        // The shared delay applies only while every poll qualifies. A gap
        // ends this run, but a returning metric can resume its own timer.
        let Some(first) = earliest else {
            self.end_run();
            return None;
        };
        Some(first.min(*self.continuous_since.get_or_insert(now)))
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Shortcut {
    None,
    Requested,
    Confirming,
}

#[derive(Clone, Copy, Serialize)]
pub struct Control {
    id: u64,
    #[serde(skip)]
    start: Instant,
    #[serde(skip)]
    on_battery_since: Instant,
    extended: bool,
    #[serde(skip)]
    shortcut: Shortcut,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Choice {
    Extend,
    Now,
}

impl Control {
    fn new(start: Instant, on_battery_since: Instant) -> Self {
        // A stale browser tab may outlive the monitor. Use a fresh ID across
        // restarts and keep it within JavaScript's 53-bit integer range.
        // Zero disables interactive controls without stopping monitoring.
        let id = getrandom::u64().unwrap_or_default() >> 11;
        Self {
            id,
            start,
            on_battery_since,
            extended: false,
            shortcut: Shortcut::None,
        }
    }
}

// Windows may report success on either side of the actual sleep.
#[derive(Default)]
struct Resume {
    last_wake: Option<u64>,
    // A poll gap is provisional until Windows accepts the request.
    paused_at: Option<Instant>,
}

#[derive(Default)]
struct Rule {
    control: Option<Control>,
    since: Option<Instant>,
    last_battery: Option<Instant>,
    thresholds: Thresholds,
    missed_poll: bool,
    // A later emergency shutdown must not shorten the quiet period
    // before the next ordinary countdown can start.
    suspend_until: Option<Instant>,
    shutdown_sent: Option<(Urgency, Instant)>,
    retry: Option<(Urgency, Instant)>,
    queued: Option<Request>,
}

impl Rule {
    fn clear_timers(&mut self) {
        self.control = None;
        self.since = None;
        self.thresholds = Thresholds::default();
        self.last_battery = None;
        self.missed_poll = false;
        self.queued = None;
    }

    fn evaluate_sample(
        &mut self,
        rules: &Shutdown,
        state: &Sample,
        now: Instant,
        paused_at: Option<Instant>,
    ) -> Decision {
        use Action::*;
        // Windows may accept a request and subsequently cancel it. Require
        // the current policy to qualify again before repeating the request.
        if self.shutdown_sent.is_some_and(|(_, until)| now >= until) {
            self.shutdown_sent = None;
        }
        if self.suspend_until.is_some_and(|until| now >= until) {
            self.suspend_until = None;
        }
        if let Some(control) = self.control.filter(|c| c.extended) {
            self.thresholds.extend(control.start);
        }
        let previous_miss = self.missed_poll;
        self.missed_poll = state.power == Power::Unknown;
        match state.power {
            Power::Online | Power::Calibrating => {
                if state.mains_restored() {
                    *self = Self::default();
                } else {
                    self.clear_timers();
                }
                return Decision::default();
            }
            Power::Unknown => {
                // Missing telemetry never satisfies an ordinary threshold. Only
                // an explicit loss policy can act after a confirmed outage.
                self.thresholds.end_run();
                let Some((limit, last)) = rules.contact_loss_seconds.zip(self.last_battery) else {
                    return Decision::action(self.thresholds.waiting_action());
                };
                if self.shutdown_sent.is_some() {
                    return Decision::action(Sent);
                }
                // While the helper is pending, a pause can defer an old
                // deadline but cannot restore expired outage history.
                let last = paused_at.map_or(last, |pause| last.max(pause));
                let left = limit as f64 - now.duration_since(last).as_secs_f64();
                // One slow request can exceed a short configured limit.
                if !previous_miss && left <= 0.0 {
                    return Decision {
                        action: Pending,
                        remaining_seconds: Some(0.0),
                    };
                }
                return self.request(rules, Urgency::Normal, now, left);
            }
            Power::OnBattery | Power::LowBattery | Power::ForcedShutdown => {
                self.last_battery = Some(now);
            }
        }
        let level = Urgency::for_sample(rules, state.power);
        // The helper can return on wake. Do not consume another ordinary
        // countdown during duplicate suppression. Emergencies still escalate.
        let pending = if self.suspend_until.is_some() {
            if level == Urgency::Suspend {
                return Decision::action(Sent);
            }
            None
        } else {
            let elapsed = now.duration_since(*self.since.get_or_insert(now)).as_secs();
            self.thresholds.update(rules, state, elapsed, now)
        };
        if self
            .shutdown_sent
            .is_some_and(|(sent, _)| sent.suppresses(rules, level))
        {
            return Decision::action(Sent);
        }
        if level > Urgency::Normal {
            return self.request(rules, level, now, 0.0);
        }
        let Some(start) = pending else {
            return Decision::action(self.thresholds.waiting_action());
        };
        let control = self
            .control
            .get_or_insert_with(|| Control::new(start, self.since.unwrap_or(now)));
        // A returning metric may change the earliest timer without
        // interrupting the current, continuously qualifying countdown.
        control.start = start;
        control.extended = self.thresholds.extended_from.is_some();
        let delay = rules.delay_seconds as f64;
        let mut left = delay - now.duration_since(start).as_secs_f64();
        if let Some(granted) = self.thresholds.extended_from {
            left = left.max(delay + 60. - now.duration_since(granted).as_secs_f64());
        }
        match control.shortcut {
            Shortcut::None => {}
            Shortcut::Requested => {
                return Decision {
                    action: Action::Pending,
                    remaining_seconds: Some(0.),
                };
            }
            Shortcut::Confirming => left = 0.,
        }
        self.request(rules, level, now, left)
    }

    fn request(&self, rules: &Shutdown, level: Urgency, now: Instant, left: f64) -> Decision {
        if left > 0.0 {
            return Decision {
                action: Action::Pending,
                remaining_seconds: Some(left),
            };
        }
        if self
            .retry
            .is_some_and(|(failed, until)| level <= failed && until > now)
        {
            return Decision::action(Action::LocalError);
        }
        Decision::action(if rules.dry_run {
            Action::DryRun
        } else {
            Action::Shutdown
        })
    }
}

impl Decision {
    fn action(action: Action) -> Self {
        Self {
            action,
            remaining_seconds: None,
        }
    }
}

fn command(system: &Path, force: bool, reason: Option<&str>) -> Command {
    let mut cmd = Command::new(system.join("shutdown.exe"));
    cmd.args(["/s", "/t", "0"]);
    if force {
        cmd.arg("/f");
    }
    if let Some(code) = reason {
        cmd.args(["/d", code]);
    }
    cmd
}

const COMMAND_TIMEOUT: Duration = Duration::from_secs(7);

async fn dispatch<'a, F: Future<Output = Result<std::process::ExitStatus, String>>>(
    config: &'a Config,
    dir: &Path,
    live: &Mutex<Live>,
    execute: impl Fn(Option<&'a str>) -> F,
) -> CommandResult {
    let reason = config.shutdown.reason.as_deref();
    let status = execute(reason).await?;
    if status.success() {
        return Ok(());
    }
    if reason.is_none() {
        return Err(status.to_string());
    }
    if !after_feeds(live, |state, _| {
        state.still_qualifies(config, Urgency::Normal)
    })
    .await
    {
        return Err(status.to_string());
    }
    // The first command may have spanned several polls. Only the current
    // decision can authorize starting another shutdown process.
    log::record(
        dir,
        "Shutdown with reason failed. Retrying with Windows default.",
    );
    let status = execute(None).await?;
    if status.success() {
        Ok(())
    } else {
        Err(status.to_string())
    }
}

#[cfg(not(feature = "test-recorder"))]
async fn run_command(
    rules: &Shutdown,
    _dir: &Path,
    reason: Option<&str>,
) -> Result<std::process::ExitStatus, String> {
    use std::process::Stdio;
    let root = std::env::var_os("SystemRoot").ok_or("Missing SystemRoot")?;
    let system = PathBuf::from(root).join("System32");
    command(&system, rules.force, reason)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .map_err(|e| e.to_string())
}

#[cfg(feature = "test-recorder")]
async fn run_command(
    rules: &Shutdown,
    dir: &Path,
    reason: Option<&str>,
) -> Result<std::process::ExitStatus, String> {
    use std::io::Write;
    let cmd = command(Path::new("System32"), rules.force, reason);
    let args = cmd
        .as_std()
        .get_args()
        .map(|v| v.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("requests.txt"))
        .map_err(|e| e.to_string())?;
    writeln!(file, "{args}").map_err(|e| e.to_string())?;
    Ok(std::process::ExitStatus::default())
}

async fn suspend_pc(action: PowerAction, _dir: &Path) -> CommandResult {
    let mode = match action {
        PowerAction::Sleep => "sleep",
        PowerAction::Hibernate => "hibernate",
        PowerAction::Shutdown => unreachable!(),
    };
    #[cfg(feature = "test-recorder")]
    {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(_dir.join("requests.txt"))
            .map_err(|e| e.to_string())?;
        writeln!(file, "{mode}").map_err(|e| e.to_string())
    }
    #[cfg(all(not(feature = "test-recorder"), windows))]
    {
        let output = Command::new(std::env::current_exe().map_err(|e| e.to_string())?)
            .args(["--suspend-helper", mode])
            .stdin(std::process::Stdio::null())
            .creation_flags(0x08000000)
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|e| e.to_string())?;
        if output.status.success() {
            Ok(())
        } else {
            let error = String::from_utf8_lossy(&output.stderr);
            let detail = error
                .lines()
                .next()
                .unwrap_or("")
                .trim_start_matches("Error: ")
                .trim();
            if detail.is_empty() {
                Err(format!(
                    "Windows rejected {mode}. Check power support and shutdown rights."
                ))
            } else {
                Err(format!("{mode}: {detail}"))
            }
        }
    }
    #[cfg(all(not(feature = "test-recorder"), not(windows)))]
    Err(format!("{mode} requires Windows"))
}

struct PendingSample {
    sample: Sample,
    error: Option<String>,
    acquired: SystemTime,
    observed: Instant,
}

#[derive(Default)]
pub struct Live {
    pub hooks: Hooks,
    pub on_backup: bool,
    backups: Arc<[Backup]>,
    backup_interval: Option<u64>,
    feeds_changed: bool,
    checking_feeds: Option<Arc<tokio::sync::Notify>>,
    pending_sample: Option<PendingSample>,
    pub(crate) feed_poll_started: Option<Instant>,
    completed: Option<(SystemTime, Instant)>,
    pub history: crate::history::History,
    pub sample: Sample,
    pub first_miss: bool,
    pub error: Option<String>,
    pub shutdown_error: Option<String>,
    pub registration: String,
    control: Option<Control>,
    wake: Arc<tokio::sync::Notify>,
    release: Option<tokio::sync::watch::Sender<bool>>,
    decision: Decision,
    qualifying: Option<Request>,
    resume: Option<Resume>,
    latest_decision: Decision,
    checked: Option<SystemTime>,
    observed: Option<Instant>,
}

fn fresh(at: SystemTime, observed: Instant, config: &Config) -> bool {
    within_limit(at, observed, config.main_interval() + 8)
}

fn within_limit(at: SystemTime, observed: Instant, seconds: u64) -> bool {
    let limit = Duration::from_secs(seconds);
    // Wall time catches sleep on clocks that pause during suspend. Monotonic
    // time prevents a clock correction from extending a sample's lifetime.
    observed.elapsed() <= limit && at.elapsed().is_ok_and(|age| age <= limit)
}

impl Live {
    #[cfg(windows)]
    pub fn has_polled(&self) -> bool {
        self.observed.is_some()
    }
    // A configured polling interval can exceed the old helper's entire
    // startup deadline. Allow the candidate to retry a failed read early.
    #[cfg(any(test, windows))]
    pub fn retry_update_poll(&self, config: &Config) -> bool {
        if !config.shutdown.dry_run
            && self.observed.is_some()
            && self.sample.power == Power::Unknown
        {
            self.wake.notify_one();
            return true;
        }
        false
    }
    // The installer needs a reading from SYSTEM itself, whose environment
    // may be older than the machine variables visible to the preflight.
    pub fn service_ready(&self, config: &Config) -> bool {
        config.shutdown.dry_run
            || (self.current(config).power != Power::Unknown
                && (!config.nut.secondary || self.registration == crate::secondary::REGISTERED))
    }
    pub fn with_history(history: crate::history::History) -> Self {
        Self {
            history,
            ..Default::default()
        }
    }

    pub(crate) fn fresh(&self, config: &Config) -> bool {
        self.checked
            .zip(self.observed)
            .is_some_and(|(at, observed)| fresh(at, observed, config))
    }

    // A completed poll can be younger than its main UPS sample by one
    // backup timeout. Use its clock only for continuity, never dispatch.
    fn cycle_fresh(&self, config: &Config) -> bool {
        self.completed
            .map_or_else(|| self.fresh(config), |(wall, at)| fresh(wall, at, config))
    }

    pub fn set_backups(&mut self, observers: &[Observer]) {
        self.backup_interval = observers
            .iter()
            .filter(|o| o.nut.backup_priority.is_some())
            .map(|o| o.interval)
            .min();
        self.backups = observers
            .iter()
            .filter(|o| o.nut.backup_priority.is_some())
            .map(|o| (o.nut.clone(), o.live.clone()))
            .collect();
        // If a previous poll is running, keep the dispatch gate closed
        // across its completion until the new feeds have also been read.
        self.feeds_changed = true;
        self.checking_feeds.get_or_insert_default();
        self.wake.notify_one();
    }

    // A shutdown decision needs a fresh reading from every feed. Poll them
    // together at the shortest interval. The main timeout must remain safe
    // even if all backups are removed during an outage.
    pub(crate) fn poll_interval(&self, config: &Config) -> u64 {
        self.backup_interval
            .map_or(config.main_interval(), |seconds| {
                seconds.min(config.main_interval())
            })
    }

    pub fn checking_feeds(&self) -> bool {
        self.checking_feeds.is_some()
    }

    // A confirmed emergency can span a hook and two consecutive feed
    // timeouts. Allow one extra NUT timeout only for an in-flight emergency
    // across a missing main reading. Keep the allowance for checks that
    // overlap the request even if that backup is subsequently removed.
    fn request_fresh(&self, config: &Config, r: Request, power: Power) -> bool {
        let extra = if r.level > Urgency::Normal
            && power == Power::Unknown
            && (!self.on_backup || self.feeds_changed)
            && r.checked_backups
        {
            5
        } else {
            0
        };
        within_limit(r.acquired, r.observed, config.main_interval() + 8 + extra)
    }

    fn still_qualifies(&self, config: &Config, level: Urgency) -> bool {
        self.fresh(config)
            && self.qualifying.is_some_and(|latest| {
                (latest.level == Urgency::Suspend) == (level == Urgency::Suspend)
                    && self.request_fresh(config, latest, self.sample.power)
            })
    }

    fn dispatch_level(&self, config: &Config, request: Request) -> Option<Urgency> {
        if !self.still_qualifies(config, request.level) {
            return None;
        }
        // A fresh emergency independently authorizes shutdown even if
        // the original request expired during the before-shutdown hook.
        let level = self.qualifying?.level;
        (level > Urgency::Normal || fresh(request.acquired, request.observed, config))
            .then_some(level)
    }

    pub fn current(&self, config: &Config) -> Sample {
        self.current_at(config.main_interval())
    }

    pub fn current_at(&self, seconds: u64) -> Sample {
        if self
            .checked
            .zip(self.observed)
            .is_some_and(|(wall, at)| within_limit(wall, at, seconds + 8))
        {
            self.sample.clone()
        } else {
            Sample::default()
        }
    }

    fn stage(&mut self, poll: &Poll) {
        self.pending_sample = Some(PendingSample {
            sample: poll.reading.as_ref().ok().cloned().unwrap_or_default(),
            error: poll.reading.as_ref().err().cloned(),
            acquired: poll.acquired,
            observed: poll.observed,
        });
    }

    fn pending(&self, config: &Config) -> Option<&PendingSample> {
        self.pending_sample
            .as_ref()
            .filter(|p| fresh(p.acquired, p.observed, config))
    }

    pub fn read_error(&self, config: &Config) -> Option<&str> {
        self.pending(config)
            .map_or(&self.error, |p| &p.error)
            .as_deref()
    }

    pub fn replied_since(&self, start: Instant) -> bool {
        self.observed.is_some_and(|at| at >= start)
    }

    // Show the main and backup readings as they arrive. Only a complete
    // poll may authorize a power action or handoff. If both reads are slow,
    // show unknown until a fresh reading arrives.
    pub fn telemetry(&self, config: &Config) -> Option<&Sample> {
        self.pending(config)
            .map(|p| &p.sample)
            .or_else(|| self.fresh(config).then_some(&self.sample))
    }

    pub fn controls(&self, config: &Config) -> Option<Control> {
        let decision = self.decision(config);
        self.control.filter(|c| {
            c.id != 0
                && c.shortcut == Shortcut::None
                && self.sample.power == Power::OnBattery
                && decision.action == Action::Pending
                && decision.remaining_seconds.is_some_and(|s| s > 0.)
        })
    }

    pub fn choose(&mut self, config: &Config, id: u64, choice: Choice) -> bool {
        let Some(mut control) = self.controls(config).filter(|c| c.id == id) else {
            return false;
        };
        match choice {
            Choice::Extend if control.extended => return false,
            Choice::Extend => {
                control.extended = true;
                *self.decision.remaining_seconds.as_mut().unwrap() += 60.;
            }
            Choice::Now => {
                control.shortcut = Shortcut::Requested;
                self.decision.remaining_seconds = Some(0.);
                self.wake.notify_one();
            }
        }
        self.control = Some(control);
        true
    }

    fn record(
        &mut self,
        sample: Sample,
        error: Option<String>,
        acquired: SystemTime,
        now: Instant,
        interval: u64,
    ) {
        self.history.record(
            chrono::DateTime::<chrono::Utc>::from(acquired).timestamp_millis(),
            &sample,
            interval,
        );
        // The desktop can refresh several times between completed polls.
        self.first_miss = sample.power == Power::Unknown
            && (self.observed.is_none() || self.sample.power != Power::Unknown);
        self.sample = sample;
        self.error = error;
        self.checked = Some(acquired);
        self.observed = Some(now);
    }

    fn begin_poll(&mut self) {
        // A response already in flight when Run now was clicked can
        // revoke the request or escalate it, but cannot confirm it.
        if let Some(control) = &mut self.control
            && control.shortcut == Shortcut::Requested
        {
            control.shortcut = Shortcut::Confirming;
        }
    }

    #[cfg(any(test, all(windows, not(feature = "test-recorder"))))]
    pub fn countdown_start(&self) -> Option<Instant> {
        self.control.map(|control| control.start)
    }

    #[cfg(any(test, all(windows, not(feature = "test-recorder"))))]
    pub fn tray_action(&self) -> Action {
        // A running suspend or its failure can replace the dashboard action
        // between a missed poll and the tray refresh. Keep the warning until
        // another poll, a shutdown in progress or an accepted request.
        if self.sample.power == Power::Unknown
            && !matches!(self.decision.action, Action::Shutdown | Action::Sent)
        {
            self.latest_decision.action
        } else {
            self.decision.action
        }
    }

    pub fn decision(&self, config: &Config) -> Decision {
        let fresh = self.fresh(config);
        if !fresh && !(self.checking_feeds() && self.cycle_fresh(config)) {
            return Decision::default();
        }
        let Some(reading) = self.telemetry(config) else {
            return Decision::default();
        };
        // A new main reading can precede the full backup decision. Do
        // not attach a previous countdown or its controls to a new state.
        if reading.power != self.sample.power {
            if matches!(self.decision.action, Action::Pending | Action::DryRun) {
                return Decision::action(Action::AwaitingMetric);
            }
            if !fresh {
                return Decision::default();
            }
        }
        // An OB reply can drop a metric without changing the power flag.
        // Check all ordinary triggers at the reading time before allowing
        // any changes to the previous countdown.
        if reading.power == Power::OnBattery
            && matches!(self.decision.action, Action::Pending | Action::DryRun)
            && let (Some(control), Some(pending)) = (self.control, self.pending(config))
        {
            let elapsed = pending
                .observed
                .duration_since(control.on_battery_since)
                .as_secs();
            if !Thresholds::conditions(&config.shutdown, reading, elapsed).contains(&Some(true)) {
                return Decision::action(Action::AwaitingMetric);
            }
        }
        // An old dashboard tab can submit Run now while another feed is
        // still responding. Stop accepting it as soon as a backup replies OL.
        if matches!(self.decision.action, Action::Pending | Action::DryRun)
            && self.checking_feeds()
            && let Some(start) = self.feed_poll_started
            && self.backups.iter().any(|(_, target)| {
                let feed = target.lock().unwrap();
                feed.replied_since(start) && feed.fresh(config) && backup_available(&feed.sample)
            })
        {
            return Decision::default();
        }
        let mut decision = self.decision.clone();
        let start = if self.sample.power == Power::Unknown {
            self.completed.map(|(_, at)| at).or(self.observed)
        } else {
            self.observed
        };
        if let (Some(left), Some(at)) = (&mut decision.remaining_seconds, start) {
            *left = (*left - at.elapsed().as_secs_f64()).max(0.0);
        }
        decision
    }
}

type Reading = Result<Sample, String>;

const READ_TIMEOUT: Duration = Duration::from_secs(5);

pub async fn read(nut: &Nut, secrets: &Secrets) -> Reading {
    let start = SystemTime::now();
    let limit = READ_TIMEOUT;
    let sample = timeout(limit, nut::read(nut, secrets))
        .await
        .map_err(|_| "NUT timed out")?
        .map_err(|e| e.to_string())?;
    // A suspended host may wake with an old reply still buffered.
    if !start.elapsed().is_ok_and(|age| age <= limit) {
        return Err("NUT response expired".into());
    }
    if sample.power == Power::Unknown {
        return Err("Missing or ambiguous UPS status".into());
    }
    Ok(sample)
}

// These workers never run rules, hooks, secondary registration or PC commands.
pub struct Observer {
    pub nut: Nut,
    pub interval: u64,
    pub live: Arc<Mutex<Live>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl Observer {
    pub fn start(
        nut: &Nut,
        interval: u64,
        secrets: Arc<Secrets>,
        history: crate::history::History,
    ) -> Self {
        let live = Arc::new(Mutex::new(Live::with_history(history)));
        // Backups share a poll cycle with the main UPS. Monitors remain independent.
        let task = nut.backup_priority.is_none().then(|| {
            let target = nut.clone();
            let state = live.clone();
            tokio::spawn(async move {
                loop {
                    observe_device(&target, &secrets, &state, interval).await;
                    sleep(Duration::from_secs(interval)).await;
                }
            })
        });
        Self {
            nut: nut.clone(),
            interval,
            live,
            task,
        }
    }

    pub async fn stop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
            let _ = task.await;
        }
    }
}

impl Drop for Observer {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

pub(crate) fn backup_available(sample: &Sample) -> bool {
    // Some drivers report utility power even with the output switched off.
    sample.mains_restored()
        && sample.status.as_deref().is_some_and(|flags| {
            let mut flags = flags.split_ascii_whitespace();
            flags.clone().any(|f| f == "OL") && !flags.any(|f| matches!(f, "OFF" | "FSD" | "OB"))
        })
}

async fn observe_device(nut: &Nut, secrets: &Secrets, live: &Mutex<Live>, interval: u64) -> bool {
    let (sample, error) = match read(nut, secrets).await {
        Ok(sample) => (sample, None),
        Err(error) => (Sample::default(), Some(error)),
    };
    let online = backup_available(&sample);
    live.lock()
        .unwrap()
        .record(sample, error, SystemTime::now(), Instant::now(), interval);
    online
}

type Backup = (Nut, Arc<Mutex<Live>>);

struct Poll {
    on_backup: bool,
    reading: Reading,
    acquired: SystemTime,
    observed: Instant,
}

impl From<Reading> for Poll {
    fn from(reading: Reading) -> Self {
        Self {
            reading,
            on_backup: false,
            acquired: SystemTime::now(),
            observed: Instant::now(),
        }
    }
}

// A configuration edit can start a new check after the previous poll
// wakes us. Authorize under the same lock that verifies the gate is open.
pub(crate) async fn after_feeds<T>(
    live: &Mutex<Live>,
    decide: impl FnOnce(&mut Live, bool) -> T,
) -> T {
    let mut waited = false;
    loop {
        let done = {
            let mut state = live.lock().unwrap();
            let Some(done) = &state.checking_feeds else {
                return decide(&mut state, waited);
            };
            done.clone().notified_owned()
        };
        done.await;
        waited = true;
    }
}

// Never rely on the previous cycle: even the first urgent reading after
// startup must be checked against all selected feeds. Read them in parallel
// so a dead server costs at most one NUT timeout, independent of device count.
async fn protected_read(config: &Config, secrets: &Arc<Secrets>, live: &Mutex<Live>) -> Poll {
    let started = SystemTime::now();
    let start = Instant::now();
    let (backups, interval) = {
        let mut state = live.lock().unwrap();
        state.feed_poll_started = (!state.backups.is_empty()).then_some(start);
        state.feeds_changed = false;
        if !state.backups.is_empty() {
            state.checking_feeds.get_or_insert_default();
        }
        (state.backups.clone(), state.poll_interval(config))
    };
    if backups.is_empty() {
        return read(&config.nut, secrets).await.into();
    }
    let mut checks = tokio::task::JoinSet::new();
    for (nut, state) in backups.iter() {
        let (nut, state, secrets, interval) = (
            nut.clone(),
            state.clone(),
            secrets.clone(),
            // History can span the previous poll's slowest feed and
            // this device's own timeout. Freshness limits stay unchanged.
            interval + READ_TIMEOUT.as_secs(),
        );
        checks.spawn(async move {
            observe_device(&nut, &secrets, &state, interval)
                .await
                .then_some(state)
        });
    }
    // The backup tasks are already polling in parallel. Stamp the main
    // reading now so a slow backup cannot extend its useful lifetime.
    let mut main = Poll::from(read(&config.nut, secrets).await);
    // A second failed read can confirm the contact-loss display while
    // we wait. It grants no authority to dispatch a command.
    live.lock().unwrap().stage(&main);
    let mut online = Vec::new();
    while let Some(result) = checks.join_next().await {
        if let Ok(Some(source)) = result {
            online.push(source);
        }
    }
    // Discard the whole cycle if a suspend or clock jump interrupted it.
    let limit = READ_TIMEOUT + Duration::from_secs(1);
    if start.elapsed() > limit || !started.elapsed().is_ok_and(|age| age <= limit) {
        live.lock().unwrap().feed_poll_started = None;
        return Poll::from(Err("NUT response expired".into()));
    }
    // Demotion or a connection edit replaces the observer. Only count
    // replies from devices that are still selected when this poll closes.
    if !main.reading.as_ref().is_ok_and(Sample::mains_restored) {
        let state = live.lock().unwrap();
        main.on_backup = state
            .backups
            .iter()
            .any(|(_, current)| online.iter().any(|source| Arc::ptr_eq(source, current)));
    }
    main
}

pub async fn run(config: Arc<Config>, secrets: Arc<Secrets>, dir: PathBuf, live: Arc<Mutex<Live>>) {
    let monitor = drive(
        &config,
        &dir,
        &live,
        || protected_read(&config, &secrets, &live),
        |level| execute(&config, &dir, &live, level),
    );
    if config.nut.secondary && !config.shutdown.dry_run {
        let (release, released) = tokio::sync::watch::channel(false);
        live.lock().unwrap().release = Some(release);
        tokio::join!(
            monitor,
            crate::secondary::run(&config.nut, &secrets, &dir, &live, released)
        );
    } else {
        monitor.await
    }
}

async fn execute(config: &Config, dir: &Path, live: &Mutex<Live>, level: Urgency) -> CommandResult {
    live.lock().unwrap().hooks.fire(dir, Event::Shutdown);
    if level == Urgency::Suspend {
        suspend_pc(config.shutdown.action, dir).await
    } else {
        dispatch(config, dir, live, |reason| {
            run_command(&config.shutdown, dir, reason)
        })
        .await
    }
}

type CommandResult = Result<(), String>;

// Poll independently of the command timeout. Pin the read across command
// completions so neither DNS nor an in-progress NUT read has to restart.
async fn drive<R, D>(
    config: &Config,
    dir: &Path,
    live: &Mutex<Live>,
    mut poll: impl FnMut() -> R,
    send: impl Fn(Urgency) -> D,
) where
    R: Future,
    R::Output: Into<Poll>,
    D: Future<Output = CommandResult>,
{
    let wake = live.lock().unwrap().wake.clone();
    let mut rule = Rule::default();
    let mut in_flight = None;
    // The poll and the command share a task. Stop a pending hook on
    // backup recovery, but retain the result once Windows was called.
    use std::sync::atomic::{AtomicBool, Ordering};
    let dispatched = AtomicBool::new(false);
    let start = |request| {
        dispatched.store(false, Ordering::Relaxed);
        Box::pin(attempt(config, dir, live, request, |level| {
            dispatched.store(true, Ordering::Relaxed);
            send(level)
        }))
    };
    let mut command: Option<std::pin::Pin<Box<_>>> = None;
    let mut wait = Duration::ZERO;
    loop {
        let pause = wait;
        let next = async {
            tokio::select! { _ = sleep(pause) => {}, _ = wake.notified() => {} }
            live.lock().unwrap().begin_poll();
            poll().await
        };
        tokio::pin!(next);
        let reading = loop {
            tokio::select! {
                biased;
                // Process a simultaneous recovery before acting on an escalation.
                reading = &mut next => break reading,
                result = async { command.as_mut().unwrap().await }, if command.is_some() => {
                    command = None;
                    in_flight = None;
                    match result {
                        Some((level, result)) => {
                            if let Some(request) = rule.finish(config, dir, live, level, result) {
                                in_flight = Some(request.level);
                                command = Some(start(request));
                            }
                        }
                        None => {
                            let mut state=live.lock().unwrap();
                            state.decision=state.latest_decision.clone();
                            if state.decision.action==Action::Shutdown {state.decision=Decision::default();}
                            rule.queued=None;
                            state.resume = None;
                            log::record(dir, "Cancelled power action because the reading expired or no longer qualifies");
                        }
                    }
                }
            }
        };
        let poll_result = reading.into();
        wait = Duration::from_secs(live.lock().unwrap().poll_interval(config));
        if poll_result
            .reading
            .as_ref()
            .is_ok_and(Sample::mains_restored)
            || (poll_result.on_backup && !dispatched.load(Ordering::Relaxed))
        {
            command = None;
            in_flight = None;
        }
        if let Some(request) = rule.observe_poll(config, dir, live, poll_result, in_flight) {
            in_flight = Some(request.level);
            command = Some(start(request));
        }
    }
}

async fn attempt<F: Future<Output = CommandResult>>(
    config: &Config,
    dir: &Path,
    live: &Mutex<Live>,
    request: Request,
    send: impl FnOnce(Urgency) -> F,
) -> Option<(Urgency, CommandResult)> {
    let hooks = after_feeds(live, |state, _| {
        state.dispatch_level(config, request)?;
        Some(state.hooks.clone())
    })
    .await?;
    let valid = if hooks.has(Event::BeforeShutdown) {
        if timeout(
            Duration::from_secs(2),
            hooks.run(dir, Event::BeforeShutdown),
        )
        .await
        .is_err()
        {
            log::record(dir, "Before-shutdown hooks timed out");
        }
        // A slow backup can occupy most of two successive poll cycles.
        // Only the completed poll can renew an ordinary request that was
        // still valid when the hook finished. A cleared trigger revokes it.
        live.lock()
            .unwrap()
            .dispatch_level(config, request)
            .is_some()
    } else {
        true
    };
    let level = after_feeds(live, |state, waited| {
        let level = if waited && valid && state.still_qualifies(config, request.level) {
            state.qualifying?.level
        } else {
            state.dispatch_level(config, request)?
        };
        if level == Urgency::Suspend {
            if state.current(config).power != Power::OnBattery {
                return None;
            }
            // A pause during a before hook is not a wake from our own suspend.
            state.resume = Some(Resume {
                last_wake: wake_time(),
                paused_at: None,
            });
        }
        Some(level)
    })
    .await?;
    let command = send(level);
    tokio::pin!(command);
    let result = if level == Urgency::Suspend {
        // The first timer can expire during sleep. Start the final grace
        // period only when the monitor is running again, so Windows can
        // report the actual result. Emergencies still preempt the helper.
        match timeout(Duration::from_secs(28), &mut command).await {
            Ok(result) => Ok(result),
            Err(_) => timeout(Duration::from_secs(2), command).await,
        }
    } else {
        // A fallback without a reason may wait for a full feed check.
        let budget = if config.shutdown.reason.is_some() && !live.lock().unwrap().backups.is_empty()
        {
            COMMAND_TIMEOUT + Duration::from_secs(5)
        } else {
            COMMAND_TIMEOUT
        };
        timeout(budget, command).await
    }
    .unwrap_or_else(|_| Err("command timed out".into()));
    // Once dispatched, retain the outcome and its retry delay even if a
    // newer sample now qualifies for a different action.
    Some((level, result))
}

fn wake_time() -> Option<u64> {
    #[cfg(all(windows, not(feature = "test-recorder")))]
    {
        crate::suspend::last_wake()
    }
    #[cfg(any(not(windows), feature = "test-recorder"))]
    {
        None
    }
}

impl Rule {
    fn check_resume(
        &mut self,
        state: &mut Live,
        config: &Config,
        now: Instant,
        wake_time: impl FnOnce() -> Option<u64>,
    ) {
        let stale = !state.cycle_fresh(config);
        let Some(watch) = &mut state.resume else {
            return;
        };
        let wake = wake_time();
        let resumed = wake
            .zip(watch.last_wake)
            .is_some_and(|(new, old)| new != old);
        watch.last_wake = wake.or(watch.last_wake);
        if resumed || (stale && self.suspend_until.is_some()) {
            state.resume = None;
            self.clear_timers();
            self.last_battery = Some(now);
            self.suspend_until = Some(now + Duration::from_secs(120));
        } else if stale {
            // The helper can still reject this request. Let the normal
            // continuity rules expire outage history and ordinary timers.
            watch.paused_at = Some(now);
        }
    }

    fn observe_poll(
        &mut self,
        config: &Config,
        dir: &Path,
        live: &Mutex<Live>,
        poll: Poll,
        in_flight: Option<Urgency>,
    ) -> Option<Request> {
        let Poll {
            on_backup,
            reading,
            acquired,
            observed: now,
        } = poll;
        let (sample, error) = match reading {
            Ok(sample) => (sample, None),
            Err(err) => (Sample::default(), Some(err)),
        };
        let mut state = live.lock().unwrap();
        // Keep the handoff veto until this lock also covers the new
        // decision and history entry. The command shares this poll task.
        if !state.feeds_changed
            && let Some(done) = state.checking_feeds.take()
        {
            done.notify_waiters();
        }
        // Only polls with backup checks stage a main reading.
        let checked_backups = state.pending_sample.take().is_some();
        self.control = state.control;
        // Bridge intermittent outages for one minute or three slow poll
        // intervals, whichever is longer. Never extend telemetry freshness.
        // Contact loss has its own timer based on the last confirmed outage.
        let continuity = Duration::from_secs(60.max(3 * (config.main_interval() + 8)));
        // A failed poll can finish on wake before the suspend helper.
        // Defer the loss deadline until we know whether sleep succeeded.
        self.check_resume(&mut state, config, now, wake_time);
        // A successful suspend can restart the loss interval more recently
        // than the last poll. It never refreshes the telemetry itself.
        if state
            .observed
            .max(self.last_battery)
            .is_some_and(|last| now.duration_since(last) > continuity)
        {
            if self.last_battery.is_some() {
                log::record(dir, "Cleared outage history after a long gap between polls");
            }
            self.clear_timers();
        } else if self
            .last_battery
            .is_some_and(|last| now.duration_since(last) > continuity)
        {
            self.since = None;
            self.thresholds = Thresholds::default();
        }
        self.thresholds.expire(now, continuity);
        if !fresh(acquired, now, config) {
            state.checked = None;
            self.queued = None;
            return None;
        }
        // Contact loss depends on all feeds. Start its timer only when
        // the completed poll confirms the last backup is unavailable.
        let completed = Instant::now();
        let evaluated = if sample.power == Power::Unknown {
            completed
        } else {
            now
        };
        // An edit invalidates a negative backup check. Do not end backup
        // protection until the replacement has been polled.
        // Main emergencies still enter the gated command path so that a
        // missing reading on the next poll cannot erase them.
        let waiting_for_feeds = state.feeds_changed && !on_backup && !sample.mains_restored();
        let rechecking =
            waiting_for_feeds && matches!(sample.power, Power::Unknown | Power::OnBattery);
        if !waiting_for_feeds && state.on_backup != on_backup {
            state.on_backup = on_backup;
            if on_backup {
                log::record(dir, "Online backup is blocking power actions");
            } else if sample.mains_restored() {
                log::record(dir, "Main UPS reported mains power restored");
            } else {
                log::record(dir, "Backup protection ended, evaluating the main UPS");
                // Give a still-missing main a full contact-loss interval.
                if self.last_battery.is_some() {
                    self.last_battery = Some(evaluated);
                }
            }
        }
        if sample.mains_restored()
            || (on_backup && self.retry.is_none_or(|(_, until)| until <= completed))
        {
            state.shutdown_error = None;
        }
        let mut decision = if on_backup || (rechecking && state.on_backup) {
            // Cancel countdowns without forgetting that the main lost power.
            // A backup cannot confirm or clear an outage on another UPS.
            let outage = match sample.power {
                Power::OnBattery | Power::LowBattery | Power::ForcedShutdown => true,
                Power::Unknown => self.last_battery.is_some(),
                Power::Online | Power::Calibrating => false,
            };
            // A backup coming online cannot undo an accepted command,
            // re-register a released secondary or bypass failure backoff.
            self.clear_timers();
            self.last_battery = outage.then_some(now);
            self.shutdown_sent = self.shutdown_sent.filter(|(_, until)| *until > completed);
            self.suspend_until = self.suspend_until.filter(|until| *until > completed);
            if self.shutdown_sent.is_some() {
                Decision::action(Action::Sent)
            } else {
                Decision::default()
            }
        } else {
            let paused_at = state.resume.as_ref().and_then(|watch| watch.paused_at);
            // Even during a feed edit the main reading must revoke stale
            // controls, clear recovered thresholds and break a run of misses.
            let next = self.evaluate_sample(&config.shutdown, &sample, evaluated, paused_at);
            if rechecking
                && (matches!(next.action, Action::Shutdown | Action::DryRun)
                    || (next.action == Action::Pending && state.decision.action != Action::Pending))
            {
                // Wait for the current feeds before starting an action or
                // firing a new Pending hook. Existing timers keep running.
                Decision::action(Action::AwaitingMetric)
            } else {
                next
            }
        };
        state.completed = Some((SystemTime::now(), completed));
        if self.shutdown_sent.is_none()
            && let Some(tx) = &state.release
        {
            tx.send_if_modified(std::mem::take);
        }
        // A gap ends the shared countdown and invalidates both controls.
        // Only the individual threshold timers can resume their extensions.
        if self.thresholds.continuous_since.is_none() {
            self.control = None;
        }
        state.control = self.control;
        state.latest_decision = decision.clone();
        let request = Request {
            checked_backups,
            level: Urgency::for_sample(&config.shutdown, sample.power),
            acquired,
            observed: now,
        };
        // A qualifying shutdown, including loss of contact, replaces an
        // in-flight suspend immediately. The caller drops the old future.
        let preempt = in_flight == Some(Urgency::Suspend)
            && request.level != Urgency::Suspend
            && decision.action == Action::Shutdown;
        let running = in_flight.is_some() && !preempt;
        // A backup can be added after the emergency poll started. Its
        // checks cost the same time as checks on an existing backup.
        if checked_backups && running {
            for prior in [&mut state.qualifying, &mut self.queued]
                .into_iter()
                .flatten()
            {
                prior.checked_backups = true;
            }
        }
        // Missing telemetry revokes ordinary authorization during a hook
        // or reason retry. Only a fresh emergency survives a failed poll.
        let keep_emergency = running
            && !on_backup
            && sample.power == Power::Unknown
            && state.qualifying.is_some_and(|r| {
                r.level > Urgency::Normal && state.request_fresh(config, r, sample.power)
            });
        if !keep_emergency {
            state.qualifying = (decision.action == Action::Shutdown).then_some(request);
        }
        if running {
            // Preserve a brief urgent signal across failed polls. A newer
            // valid reading supersedes it, including calibration or recovery.
            if sample.power != Power::Unknown {
                self.queued = (request.level > Urgency::Normal
                    && decision.action == Action::Shutdown)
                    .then_some(request);
            }
            decision = Decision::action(Action::Shutdown);
        }
        let launch = !running && decision.action == Action::Shutdown;
        // Display the operation that is actually running, even when the
        // next sample is missing or the UPS has changed state.
        let active_level = if running {
            in_flight
        } else {
            Some(request.level)
        };
        if launch
            || matches!(sample.power, Power::Online | Power::Calibrating)
            || (!running && self.suspend_until.is_none())
        {
            state.resume = None;
        }
        if decision.action == Action::Shutdown && active_level == Some(Urgency::Suspend) {
            decision.action = match config.shutdown.action {
                PowerAction::Sleep => Action::Sleep,
                PowerAction::Hibernate => Action::Hibernate,
                PowerAction::Shutdown => Action::Shutdown,
            };
        }
        // Keep the emergency queued behind the dispatch gate. Only the
        // replacement poll can confirm that backup protection ended.
        if waiting_for_feeds && state.on_backup && (launch || decision.action == Action::DryRun) {
            decision = Decision::action(Action::AwaitingMetric);
        }
        if state.sample.power != sample.power
            || state.error != error
            || state.decision.action != decision.action
        {
            log::record(
                dir,
                format_args!(
                    "UPS {:?}, action {:?} {}",
                    sample.power,
                    decision.action,
                    error.as_deref().unwrap_or("")
                ),
            );
        }
        if state.observed.is_none() || sample.power != state.sample.power {
            state.hooks.fire(dir, sample.power.into());
        }
        if decision.action == Action::Pending && state.decision.action != Action::Pending {
            state.hooks.fire(dir, Event::Pending);
        }
        state.decision = decision;
        let history_interval = state.poll_interval(config)
            + if checked_backups {
                READ_TIMEOUT.as_secs()
            } else {
                0
            };
        state.record(sample, error, acquired, now, history_interval);
        launch.then_some(request)
    }

    fn finish(
        &mut self,
        config: &Config,
        dir: &Path,
        live: &Mutex<Live>,
        level: Urgency,
        result: CommandResult,
    ) -> Option<Request> {
        let escalate = result.is_err() || !config.shutdown.force || level == Urgency::Suspend;
        let mut state = live.lock().unwrap();
        if level == Urgency::Suspend {
            self.check_resume(&mut state, config, Instant::now(), wake_time);
            // A wake may clear Run now before the next poll reads Live.
            state.control = self.control;
            if result.is_err() {
                state.resume = None;
            }
        }
        // A changed Windows wake timestamp confirms a sleep even when
        // the helper misses its deadline. A polling gap alone does not.
        let woke = level == Urgency::Suspend && self.suspend_until.is_some();
        let result = if woke { Ok(()) } else { result };
        state.decision = Decision::action(match result {
            Ok(()) => {
                state.hooks.fire(dir, Event::AfterShutdown);
                if !woke {
                    let until = Instant::now() + Duration::from_secs(120);
                    if level == Urgency::Suspend {
                        self.suspend_until = Some(until);
                    } else {
                        self.shutdown_sent = Some((level, until));
                    }
                }
                self.retry = None;
                // Run now authorizes only the accepted request. A cancelled
                // shutdown must qualify under the configured delay again.
                self.control = None;
                state.control = None;
                if level == Urgency::Suspend {
                    // Discard ordinary timers even if a battery poll ran
                    // after wake but before the helper reported success.
                    self.since = None;
                    self.thresholds = Thresholds::default();
                    if let Some(watch) = &state.resume {
                        if let Some(pause) = watch.paused_at {
                            // An accepted request explains the gap. Preserve
                            // newer battery readings and post-gap failures.
                            self.last_battery = self.last_battery.max(Some(pause));
                            self.missed_poll &= state.observed.is_some_and(|at| at >= pause);
                            state.resume = None;
                        } else {
                            self.last_battery = Some(Instant::now());
                            self.missed_poll = false;
                        }
                    }
                }
                // A suspend helper can finish on wake. The PC still needs
                // its login if it comes back on battery.
                if level != Urgency::Suspend
                    && let Some(tx) = &state.release
                {
                    tx.send_replace(true);
                }
                state.shutdown_error = None;
                log::record(
                    dir,
                    if woke {
                        "Windows confirmed resume after suspend"
                    } else if level == Urgency::Suspend {
                        "Suspend command succeeded"
                    } else {
                        "Shutdown command succeeded"
                    },
                );
                Action::Sent
            }
            Err(err) => {
                self.retry = Some((level, Instant::now() + Duration::from_secs(30)));
                log::record(dir, format_args!("Power action failed: {err}"));
                state.shutdown_error = Some(err);
                Action::LocalError
            }
        });
        let next = self.queued.take().filter(|r| {
            escalate && r.level > level && state.request_fresh(config, *r, state.sample.power)
        });
        if next.is_some() {
            state.decision = Decision::action(Action::Shutdown);
            log::record(dir, "Retrying shutdown after UPS escalation");
        }
        next
    }
}

#[cfg(test)]
mod tests;
