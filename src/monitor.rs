use crate::{
    config::{Config, Secrets, Shutdown},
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
    DryRun,
    Shutdown,
    Sent,
    LocalError,
}

#[derive(Default, Clone, Serialize)]
pub struct Decision {
    pub action: Action,
    pub remaining_seconds: Option<f64>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Urgency {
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

#[derive(Clone, Copy)]
struct Request {
    level: Urgency,
    acquired: SystemTime,
}

#[derive(Default)]
struct Rule {
    since: Option<Instant>,
    last_battery: Option<Instant>,
    pending: Option<Instant>,
    sent: Option<(Urgency, Instant)>,
    retry: Option<(Urgency, Instant)>,
    queued: Option<Request>,
}

impl Rule {
    fn clear_timers(&mut self) {
        self.since = None;
        self.pending = None;
        self.last_battery = None;
        self.queued = None;
    }

    fn evaluate(&mut self, rules: &Shutdown, state: &Sample, now: Instant) -> Decision {
        use Action::*;
        // Windows may accept a request and subsequently cancel it. Require
        // the current policy to qualify again before repeating the request.
        if self.sent.is_some_and(|(_, until)| now >= until) {
            self.sent = None;
        }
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
                let Some((limit, last)) = rules.contact_loss_seconds.zip(self.last_battery) else {
                    return Decision::default();
                };
                if self.sent.is_some() {
                    return Decision::action(Sent);
                }
                return self.request(
                    rules,
                    Urgency::Normal,
                    now,
                    limit as f64 - now.duration_since(last).as_secs_f64(),
                );
            }
            Power::OnBattery | Power::LowBattery | Power::ForcedShutdown => {
                self.last_battery = Some(now);
            }
        }
        let level = Urgency::from(state.power);
        let elapsed = now.duration_since(*self.since.get_or_insert(now)).as_secs();
        let triggered = rules.on_battery_seconds.is_some_and(|s| elapsed >= s)
            || rules
                .battery_below
                .zip(state.battery_percent)
                .is_some_and(|(n, v)| v <= f64::from(n))
            || rules
                .runtime_below_seconds
                .zip(state.runtime_seconds)
                .is_some_and(|(n, v)| v <= n as f64);
        if triggered {
            self.pending.get_or_insert(now);
        } else {
            self.pending = None;
        }
        if self
            .sent
            .is_some_and(|(sent, _)| rules.force || sent >= level)
        {
            return Decision::action(Sent);
        }
        if level != Urgency::Normal {
            return self.request(rules, level, now, 0.0);
        }
        let Some(start) = self.pending else {
            return Decision::default();
        };
        let left = rules.delay_seconds as f64 - now.duration_since(start).as_secs_f64();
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

fn command(system: &Path, force: bool) -> Command {
    let mut cmd = Command::new(system.join("shutdown.exe"));
    cmd.args(["/s", "/t", "0"]);
    if force {
        cmd.arg("/f");
    }
    cmd
}

const COMMAND_TIMEOUT: Duration = Duration::from_secs(7);

#[cfg(not(feature = "test-recorder"))]
async fn dispatch(force: bool, _dir: &Path) -> Result<(), String> {
    use std::process::Stdio;
    let root = std::env::var_os("SystemRoot").ok_or("Missing SystemRoot")?;
    let mut cmd = command(&PathBuf::from(root).join("System32"), force);
    cmd.kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let status = cmd.status().await.map_err(|err| err.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(status.to_string())
    }
}

#[cfg(feature = "test-recorder")]
async fn dispatch(force: bool, dir: &Path) -> Result<(), String> {
    use std::io::Write;
    let cmd = command(Path::new("System32"), force);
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
    writeln!(file, "{args}").map_err(|e| e.to_string())
}

#[derive(Default)]
pub struct Live {
    pub sample: Sample,
    pub error: Option<String>,
    pub shutdown_error: Option<String>,
    decision: Decision,
    checked: Option<SystemTime>,
    observed: Option<Instant>,
}

fn fresh(at: SystemTime, config: &Config) -> bool {
    at.elapsed()
        .is_ok_and(|age| age <= Duration::from_secs(config.poll_seconds + 8))
}

impl Live {
    fn fresh(&self, config: &Config) -> bool {
        self.checked.is_some_and(|at| fresh(at, config))
    }

    pub fn current(&self, config: &Config) -> Sample {
        if self.fresh(config) {
            self.sample.clone()
        } else {
            Sample::default()
        }
    }

    pub fn decision(&self, config: &Config) -> Decision {
        if !self.fresh(config) {
            return Decision::default();
        }
        let mut decision = self.decision.clone();
        if let (Some(left), Some(at)) = (&mut decision.remaining_seconds, self.observed) {
            *left = (*left - at.elapsed().as_secs_f64()).max(0.0);
        }
        decision
    }
}

type Reading = Result<Sample, String>;

async fn read(config: &Config, secrets: &Secrets) -> Reading {
    let start = SystemTime::now();
    let limit = Duration::from_secs(5);
    let sample = timeout(limit, nut::read(&config.nut, secrets))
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

pub async fn run(config: Arc<Config>, secrets: Arc<Secrets>, dir: PathBuf, live: Arc<Mutex<Live>>) {
    drive(
        &config,
        &dir,
        &live,
        || read(&config, &secrets),
        || dispatch(config.shutdown.force, &dir),
    )
    .await
}

type CommandResult = Result<(), String>;

// Poll independently of the command timeout. Pin the read across command
// completions so neither DNS nor an in-progress NUT read has to restart.
async fn drive<R, D>(
    config: &Config,
    dir: &Path,
    live: &Mutex<Live>,
    mut poll: impl FnMut() -> R,
    send: impl Fn() -> D,
) where
    R: Future<Output = Reading>,
    D: Future<Output = CommandResult>,
{
    let mut rule = Rule::default();
    let mut command: Option<std::pin::Pin<Box<_>>> = None;
    let mut wait = Duration::ZERO;
    loop {
        let pause = wait;
        let next = async {
            sleep(pause).await;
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
                    match result {
                        Some((level, result)) => {
                            if let Some(request) = rule.finish(config, dir, live, level, result) {
                                command = Some(Box::pin(attempt(config, live, request, &send)));
                            }
                        }
                        None => {
                            live.lock().unwrap().checked = None;
                            log::record(dir, "Cancelled shutdown because the reading expired");
                        }
                    }
                }
            }
        };
        let acquired = SystemTime::now();
        wait = Duration::from_secs(config.poll_seconds);
        if matches!(&reading, Ok(s) if s.mains_restored()) {
            command = None;
        }
        if let Some(request) = rule.observe(config, dir, live, reading, acquired, command.is_some())
        {
            command = Some(Box::pin(attempt(config, live, request, &send)));
        }
    }
}

async fn attempt<F: Future<Output = CommandResult>>(
    config: &Config,
    live: &Mutex<Live>,
    request: Request,
    send: impl FnOnce() -> F,
) -> Option<(Urgency, CommandResult)> {
    if !live.lock().unwrap().fresh(config) || !fresh(request.acquired, config) {
        return None;
    }
    let result = timeout(COMMAND_TIMEOUT, send())
        .await
        .unwrap_or_else(|_| Err("command timed out".into()));
    Some((request.level, result))
}

impl Rule {
    fn observe(
        &mut self,
        config: &Config,
        dir: &Path,
        live: &Mutex<Live>,
        reading: Reading,
        acquired: SystemTime,
        running: bool,
    ) -> Option<Request> {
        let (sample, error) = match reading {
            Ok(sample) => (sample, None),
            Err(err) => (Sample::default(), Some(err)),
        };
        let mut state = live.lock().unwrap();
        // Bridge intermittent outages for one minute or three slow poll
        // intervals, whichever is longer. Never extend telemetry freshness.
        // Contact loss has its own timer based on the last confirmed outage.
        let now = Instant::now();
        let continuity = Duration::from_secs(60.max(3 * (config.poll_seconds + 8)));
        // A late poll or wall-clock adjustment can invalidate the old
        // reading without ending a confirmed outage. A long pause in
        // monitoring invalidates even the opt-in loss-of-contact rule.
        if state
            .observed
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
            self.pending = None;
        }
        if !fresh(acquired, config) {
            state.checked = None;
            self.queued = None;
            return None;
        }
        if sample.mains_restored() {
            state.shutdown_error = None;
        }
        let mut decision = self.evaluate(&config.shutdown, &sample, now);
        let request = Request {
            level: Urgency::from(sample.power),
            acquired,
        };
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
        state.decision = decision;
        state.sample = sample;
        state.error = error;
        state.checked = Some(acquired);
        state.observed = Some(now);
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
        let escalate = result.is_err() || !config.shutdown.force;
        let mut state = live.lock().unwrap();
        state.decision = Decision::action(match result {
            Ok(()) => {
                self.sent = Some((level, Instant::now() + Duration::from_secs(120)));
                self.retry = None;
                state.shutdown_error = None;
                log::record(dir, "Shutdown command succeeded");
                Action::Sent
            }
            Err(err) => {
                self.retry = Some((level, Instant::now() + Duration::from_secs(30)));
                log::record(dir, format_args!("Shutdown failed: {err}"));
                state.shutdown_error = Some(err);
                Action::LocalError
            }
        });
        let next = self
            .queued
            .take()
            .filter(|r| escalate && r.level > level && fresh(r.acquired, config));
        if next.is_some() {
            state.decision = Decision::action(Action::Shutdown);
            log::record(dir, "Retrying shutdown after UPS escalation");
        }
        next
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse;

    fn example() -> Config {
        parse(include_str!("../config.example.yaml"), &Secrets::test()).unwrap()
    }

    // Single-step the same evaluation, dispatch guard and completion paths
    // used by drive. Only the supplied mock can execute.
    impl Rule {
        async fn apply<F: Future<Output = CommandResult>>(
            &mut self,
            config: &Config,
            dir: &Path,
            live: &Mutex<Live>,
            reading: Reading,
            acquired: SystemTime,
            send: impl FnOnce() -> F,
        ) {
            if let Some(request) = self.observe(config, dir, live, reading, acquired, false) {
                let (level, result) = attempt(config, live, request, send).await.unwrap();
                self.finish(config, dir, live, level, result);
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn one_failed_poll_preserves_both_ordinary_timers_at_all_poll_intervals() {
        let dir = tempfile::tempdir().unwrap();
        for (poll, timeout) in [(5, 5), (10, 0), (60, 0)] {
            for use_delay in [true, false] {
                let mut config = example();
                config.poll_seconds = poll;
                config.shutdown.dry_run = false;
                let gap = poll * 2 + timeout;
                config.shutdown.on_battery_seconds = Some(if use_delay { 0 } else { gap });
                config.shutdown.delay_seconds = if use_delay { gap } else { 0 };
                let live = Mutex::new(Live::default());
                let mut rule = Rule::default();
                for (elapsed, reading, expected) in [
                    (0, sample(Power::OnBattery), false),
                    (poll + timeout, Err("missing".into()), false),
                    (poll, sample(Power::OnBattery), true),
                ] {
                    // Tokio time drives the rules. Age the wall-clock check
                    // separately to model the real interval between attempts.
                    let duration = Duration::from_secs(elapsed);
                    if elapsed != 0 {
                        sleep(duration).await;
                        live.lock().unwrap().checked = Some(SystemTime::now() - duration);
                    }
                    let launch = rule.observe(
                        &config,
                        dir.path(),
                        &live,
                        reading,
                        SystemTime::now(),
                        false,
                    );
                    assert_eq!(launch.is_some(), expected, "poll={poll}, delay={use_delay}");
                }
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn higher_urgency_bypasses_failure_backoff_once_per_level() {
        use Power::*;
        let mut config = example();
        config.shutdown.dry_run = false;
        config.shutdown.on_battery_seconds = Some(0);
        config.shutdown.delay_seconds = 0;
        let dir = tempfile::tempdir().unwrap();
        let live = Mutex::new(Live::default());
        let mut rule = Rule::default();
        let mut calls = 0;
        for (power, expected) in [
            (OnBattery, 1),
            (OnBattery, 1),
            (LowBattery, 2),
            (LowBattery, 2),
            (OnBattery, 2),
            (ForcedShutdown, 3),
            (ForcedShutdown, 3),
        ] {
            sleep(Duration::from_secs(1)).await;
            rule.apply(
                &config,
                dir.path(),
                &live,
                sample(power),
                SystemTime::now(),
                || async {
                    calls += 1;
                    Err("failed".into())
                },
            )
            .await;
            assert_eq!(calls, expected);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn in_flight_escalation_respects_recovery_calibration_and_force() {
        use Power::*;
        use std::cell::Cell;
        let dir = tempfile::tempdir().unwrap();
        for (after, force, fail, expected) in [
            (Unknown, false, false, 2),
            (Unknown, true, true, 2),
            (Unknown, true, false, 1),
            (Online, false, false, 1),
            (Calibrating, false, false, 1),
            (OnBattery, false, false, 1),
        ] {
            let mut config = example();
            config.poll_seconds = 1;
            config.shutdown.dry_run = false;
            config.shutdown.force = force;
            config.shutdown.on_battery_seconds = Some(0);
            config.shutdown.delay_seconds = 0;
            let live = Mutex::new(Live::default());
            let calls = Cell::new(0);
            let mut samples = [OnBattery, ForcedShutdown, after].into_iter();
            let poll = || std::future::ready(sample(samples.next().unwrap_or(after)));
            let send = || async {
                calls.set(calls.get() + 1);
                sleep(Duration::from_millis(2500)).await;
                if fail { Err("failed".into()) } else { Ok(()) }
            };
            let worker = drive(&config, dir.path(), &live, poll, send);
            assert!(timeout(Duration::from_secs(6), worker).await.is_err());
            assert_eq!(
                calls.get(),
                expected,
                "after={after:?}, force={force}, fail={fail}"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn retries_after_command_and_nut_timeouts_without_pausing_polls() {
        use std::cell::Cell;
        let mut config = example();
        config.shutdown.dry_run = false;
        config.shutdown.contact_loss_seconds = Some(15);
        let live = Mutex::new(Live::default());
        let dir = tempfile::tempdir().unwrap();
        let polls = Cell::new(0);
        let calls = Cell::new(0);
        let poll = || async {
            polls.set(polls.get() + 1);
            if polls.get() == 1 {
                return sample(Power::OnBattery);
            }
            sleep(Duration::from_secs(5)).await;
            Err("NUT timed out".into())
        };
        let send = || async {
            calls.set(calls.get() + 1);
            if calls.get() == 1 {
                std::future::pending::<()>().await;
            }
            Ok(())
        };
        // Samples at 0,10,20,... Shutdown at 20 times out at 27. First
        // eligible fresh failed poll after the 30s retry delay is at 60.
        let worker = drive(&config, dir.path(), &live, poll, send);
        tokio::pin!(worker);
        assert!(timeout(Duration::from_secs(58), &mut worker).await.is_err());
        assert_eq!(polls.get(), 7);
        assert_eq!(calls.get(), 1);
        assert_eq!(live.lock().unwrap().decision.action, Action::LocalError);
        assert!(timeout(Duration::from_secs(5), &mut worker).await.is_err());
        assert_eq!(calls.get(), 2);
        assert_eq!(live.lock().unwrap().decision.action, Action::Sent);
    }

    #[tokio::test(start_paused = true)]
    async fn brief_misses_do_not_starve_a_countdown_but_expired_data_cannot_finish_it() {
        let mut config = example();
        config.shutdown.dry_run = false;
        config.shutdown.delay_seconds = 20;
        let dir = tempfile::tempdir().unwrap();
        let live = Mutex::new(Live::default());
        let mut rule = Rule::default();
        let battery = || {
            Ok(Sample {
                power: Power::OnBattery,
                battery_percent: Some(5.),
                ..Default::default()
            })
        };
        for second in (0..=20).step_by(5) {
            if second > 0 {
                sleep(Duration::from_secs(5)).await;
            }
            let reading = if second % 10 == 5 {
                Err("stale".into())
            } else {
                battery()
            };
            let launch = rule.observe(
                &config,
                dir.path(),
                &live,
                reading,
                SystemTime::now(),
                false,
            );
            assert_eq!(launch.is_some(), second == 20);
        }
        for _ in 0..12 {
            sleep(Duration::from_secs(5)).await;
            assert!(
                rule.observe(
                    &config,
                    dir.path(),
                    &live,
                    Err("stale".into()),
                    SystemTime::now(),
                    false
                )
                .is_none()
            );
        }
        sleep(Duration::from_secs(5)).await;
        assert!(
            rule.observe(
                &config,
                dir.path(),
                &live,
                battery(),
                SystemTime::now(),
                false
            )
            .is_none()
        );
        assert_eq!(live.lock().unwrap().decision.action, Action::Pending);
    }

    #[tokio::test(start_paused = true)]
    async fn repeating_timeouts_require_confirmation_without_starving_countdowns() {
        use std::cell::Cell;
        let dir = tempfile::tempdir().unwrap();
        for (good, missed, loss, expected) in [
            (1, 1, None, 60),
            (1, 2, None, 75),
            (1, 2, Some(30), 75),
            (3, 2, Some(30), 70),
        ] {
            let mut config = example();
            config.shutdown.dry_run = false;
            config.shutdown.contact_loss_seconds = loss;
            let live = Mutex::new(Live::default());
            let count = Cell::new(0);
            let start = Instant::now();
            let poll = || async {
                let valid = count.get() % (good + missed) < good;
                count.set(count.get() + 1);
                if valid {
                    Ok(Sample {
                        power: Power::OnBattery,
                        battery_percent: Some(5.),
                        ..Default::default()
                    })
                } else {
                    sleep(Duration::from_secs(5)).await;
                    Err("timeout".into())
                }
            };
            let sent = Cell::new(None);
            let send = || async {
                assert_eq!(live.lock().unwrap().sample.power, Power::OnBattery);
                assert!(sent.replace(Some(start.elapsed().as_secs())).is_none());
                Ok(())
            };
            let worker = drive(&config, dir.path(), &live, poll, send);
            assert!(timeout(Duration::from_secs(100), worker).await.is_err());
            assert_eq!(sent.get(), Some(expected));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn first_urgent_failure_starts_the_ordinary_timer_and_keeps_error_visible() {
        let mut config = example();
        config.shutdown.dry_run = false;
        config.shutdown.delay_seconds = 31;
        config.poll_seconds = 4;
        let live = Mutex::new(Live::default());
        let dir = tempfile::tempdir().unwrap();
        let mut rule = Rule::default();
        let mut calls = 0;
        for t in (0..=32).step_by(4) {
            let power = if t == 0 {
                Power::LowBattery
            } else {
                Power::OnBattery
            };
            let reading = Sample {
                power,
                battery_percent: Some(10.),
                ..Default::default()
            };
            rule.apply(
                &config,
                dir.path(),
                &live,
                Ok(reading),
                SystemTime::now(),
                || async {
                    calls += 1;
                    if calls == 1 {
                        Err("blocked".into())
                    } else {
                        Ok(())
                    }
                },
            )
            .await;
            assert_eq!(calls, if t == 32 { 2 } else { 1 });
            assert_eq!(live.lock().unwrap().shutdown_error.is_some(), t < 32);
            sleep(Duration::from_secs(4)).await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn accepted_requests_repeat_only_while_still_eligible() {
        use Power::*;
        let dir = tempfile::tempdir().unwrap();
        for (power, loss, expected) in [
            (LowBattery, None, 2),
            (OnBattery, None, 1),
            (Unknown, None, 1),
            (Unknown, Some(30), 2),
            (Online, Some(30), 1),
        ] {
            let mut config = example();
            config.shutdown.dry_run = false;
            config.shutdown.force = true;
            config.shutdown.contact_loss_seconds = loss;
            let live = Mutex::new(Live::default());
            let mut rule = Rule::default();
            let mut calls = 0;
            for t in (0..=125).step_by(5) {
                let reading = sample(if t == 0 { LowBattery } else { power });
                rule.apply(
                    &config,
                    dir.path(),
                    &live,
                    reading,
                    SystemTime::now(),
                    || async {
                        calls += 1;
                        Ok(())
                    },
                )
                .await;
                assert_eq!(calls, if t < 120 { 1 } else { expected });
                sleep(Duration::from_secs(5)).await;
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn urgent_failure_keeps_active_normal_delay() {
        let mut config = example();
        config.shutdown.dry_run = false;
        let live = Mutex::new(Live::default());
        let dir = tempfile::tempdir().unwrap();
        let mut rule = Rule::default();
        let mut calls = 0;
        for seconds in (0..=85).step_by(5) {
            if seconds > 0 {
                sleep(Duration::from_secs(5)).await;
            }
            let power = if seconds == 55 {
                Power::LowBattery
            } else {
                Power::OnBattery
            };
            let mut reading = sample(power).unwrap();
            reading.battery_percent = Some(10.);
            rule.apply(
                &config,
                dir.path(),
                &live,
                Ok(reading),
                SystemTime::now(),
                || async {
                    calls += 1;
                    if calls == 1 {
                        Err("blocked".into())
                    } else {
                        Ok(())
                    }
                },
            )
            .await;
        }
        assert_eq!(calls, 2);
        assert_eq!(live.lock().unwrap().decision.action, Action::Sent);
    }

    #[tokio::test]
    async fn only_unforced_escalation_can_repeat_an_accepted_request_immediately() {
        use Power::*;
        let mut config = example();
        config.shutdown.dry_run = false;
        config.shutdown.delay_seconds = 0;
        config.shutdown.on_battery_seconds = Some(0);
        let dir = tempfile::tempdir().unwrap();
        for force in [false, true] {
            config.shutdown.force = force;
            let live = Mutex::new(Live::default());
            let mut rule = Rule::default();
            let mut calls = 0;
            for power in [
                OnBattery,
                OnBattery,
                LowBattery,
                OnBattery,
                LowBattery,
                ForcedShutdown,
                ForcedShutdown,
            ] {
                rule.apply(
                    &config,
                    dir.path(),
                    &live,
                    sample(power),
                    SystemTime::now(),
                    || async {
                        calls += 1;
                        Ok(())
                    },
                )
                .await;
            }
            assert_eq!(calls, if force { 1 } else { 3 });
        }
    }

    #[test]
    fn normal_thresholds_need_fresh_confirmation_after_a_missed_poll() {
        let mut config = example();
        let m = &mut config.shutdown;
        m.on_battery_seconds = Some(10);
        m.delay_seconds = 5;
        m.dry_run = false;
        let mut rule = Rule::default();
        let start = Instant::now();
        let mut check = |seconds, power, charge, runtime| {
            rule.evaluate(
                m,
                &Sample {
                    power,
                    battery_percent: charge,
                    runtime_seconds: runtime,
                    ..Default::default()
                },
                start + Duration::from_secs(seconds),
            )
        };
        use Action::*;
        use Power::*;
        assert_eq!(check(0, OnBattery, None, None).action, Idle);
        assert_eq!(
            check(10, OnBattery, None, None).remaining_seconds,
            Some(5.0)
        );
        assert_eq!(check(11, Unknown, None, None).action, Idle);
        assert_eq!(check(15, OnBattery, None, None).action, Shutdown);
        assert_eq!(check(15, Online, None, None).action, Idle);
        assert_eq!(check(16, OnBattery, Some(25.0), None).action, Pending);
        assert_eq!(check(17, Online, None, None).action, Idle);
        assert_eq!(check(21, OnBattery, None, Some(300.0)).action, Pending);
        assert_eq!(check(26, OnBattery, None, Some(299.0)).action, Shutdown);
        assert_eq!(check(27, Unknown, None, None).action, Idle);
    }

    #[test]
    fn urgent_dry_run_retry_and_latch() {
        let mut config = example();
        let m = &mut config.shutdown;
        let now = Instant::now();
        let mut rule = Rule::default();
        for power in [Power::ForcedShutdown, Power::LowBattery] {
            let sample = Sample {
                power,
                ..Default::default()
            };
            m.dry_run = true;
            assert_eq!(rule.evaluate(m, &sample, now).action, Action::DryRun);
            m.dry_run = false;
            assert_eq!(rule.evaluate(m, &sample, now).action, Action::Shutdown);
            rule.retry = Some((Urgency::from(power), now + Duration::from_secs(30)));
            assert_eq!(rule.evaluate(m, &sample, now).action, Action::LocalError);
            assert_eq!(
                rule.evaluate(m, &sample, now + Duration::from_secs(30))
                    .action,
                Action::Shutdown
            );
            rule.sent = Some((Urgency::from(power), now + Duration::from_secs(120)));
            rule.evaluate(m, &Sample::default(), now);
            assert_eq!(rule.evaluate(m, &sample, now).action, Action::Sent);
            rule.evaluate(
                m,
                &Sample {
                    power: Power::Online,
                    ..Default::default()
                },
                now,
            );
        }
    }

    #[test]
    fn stale_telemetry_cannot_request_shutdown() {
        let live = Live {
            checked: Some(SystemTime::now() - Duration::from_secs(14)),
            sample: Sample {
                power: Power::LowBattery,
                ..Default::default()
            },
            ..Default::default()
        };
        let sample = live.current(&example());
        assert_eq!(sample.power, Power::Unknown);
        assert_eq!(live.decision(&example()).action, Action::Idle);
    }

    fn sample(power: Power) -> Reading {
        Ok(Sample {
            power,
            ..Default::default()
        })
    }

    #[tokio::test(start_paused = true)]
    async fn only_live_rules_dispatch_and_success_latches_until_online() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = example();
        let live = Mutex::new(Live::default());
        let mut rule = Rule::default();
        let mut calls = 0;
        use Power::*;
        for (seconds, power, dry_run, expected) in [
            (0, LowBattery, true, Action::DryRun),
            (1, LowBattery, false, Action::LocalError),
            (29, LowBattery, false, Action::LocalError),
            (1, LowBattery, false, Action::Sent),
            (1, Unknown, false, Action::Idle),
            (1, LowBattery, false, Action::Sent),
            (1, Online, false, Action::Idle),
            (1, ForcedShutdown, false, Action::Sent),
        ] {
            sleep(Duration::from_secs(seconds)).await;
            config.shutdown.dry_run = dry_run;
            rule.apply(
                &config,
                dir.path(),
                &live,
                sample(power),
                SystemTime::now(),
                || async {
                    calls += 1;
                    if calls == 1 {
                        Err("simulated failure".into())
                    } else {
                        Ok(())
                    }
                },
            )
            .await;
            assert_eq!(live.lock().unwrap().decision.action, expected);
        }
        assert_eq!(calls, 3);
    }

    #[tokio::test(start_paused = true)]
    async fn hung_command_times_out() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = example();
        config.shutdown.dry_run = false;
        let live = Mutex::new(Live::default());
        let start = Instant::now();
        Rule::default()
            .apply(
                &config,
                dir.path(),
                &live,
                sample(Power::ForcedShutdown),
                SystemTime::now(),
                std::future::pending,
            )
            .await;
        assert!(start.elapsed() >= COMMAND_TIMEOUT);
        assert_eq!(live.lock().unwrap().decision.action, Action::LocalError);
    }

    #[tokio::test(start_paused = true)]
    async fn long_polling_gap_breaks_both_countdowns() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = example();
        config.shutdown.on_battery_seconds = Some(1);
        config.shutdown.delay_seconds = 3;
        config.shutdown.dry_run = false;
        let live = Mutex::new(Live::default());
        let mut rule = Rule::default();
        for (seconds, expected) in [(0, Action::Idle), (2, Action::Pending), (61, Action::Idle)] {
            sleep(Duration::from_secs(seconds)).await;
            rule.apply(
                &config,
                dir.path(),
                &live,
                sample(Power::OnBattery),
                SystemTime::now(),
                || async { panic!() },
            )
            .await;
            assert_eq!(live.lock().unwrap().decision.action, expected);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn loss_uses_monotonic_poll_continuity_independent_of_sample_freshness() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = example();
        config.shutdown.contact_loss_seconds = Some(30);
        config.shutdown.dry_run = false;
        for gap in [14, 61] {
            let mut rule = Rule::default();
            let live = Mutex::new(Live::default());
            let mut count = 0;
            for (seconds, reading) in [
                (0, sample(Power::OnBattery)),
                (gap, Err("timed out".into())),
                (10, Err("timed out".into())),
                (6, Err("timed out".into())),
            ] {
                sleep(Duration::from_secs(seconds)).await;
                // Prior wall time can look stale or be in the future.
                let wall = SystemTime::now();
                live.lock().unwrap().checked = Some(if seconds == 10 {
                    wall + Duration::from_secs(60)
                } else {
                    wall - Duration::from_secs(14)
                });
                assert_eq!(live.lock().unwrap().current(&config).power, Power::Unknown);
                rule.apply(&config, dir.path(), &live, reading, wall, || async {
                    count += 1;
                    Ok(())
                })
                .await;
                assert_eq!(count, usize::from(seconds == 6 && gap == 14));
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn dashboard_countdown_expires_without_dispatching_on_cached_data() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = example();
        config.poll_seconds = 8;
        config.shutdown.dry_run = false;
        config.shutdown.delay_seconds = 8;
        config.shutdown.on_battery_seconds = Some(0);
        let live = Mutex::new(Live::default());
        let request = Rule::default().observe(
            &config,
            dir.path(),
            &live,
            sample(Power::OnBattery),
            SystemTime::now(),
            false,
        );
        assert!(request.is_none());
        for (elapsed, expected) in [(0, 8.0), (7500, 0.5), (1000, 0.0)] {
            sleep(Duration::from_millis(elapsed)).await;
            let decision = live.lock().unwrap().decision(&config);
            assert_eq!(decision.action, Action::Pending);
            assert_eq!(decision.remaining_seconds, Some(expected));
        }
    }

    #[test]
    fn loss_requires_a_confirmed_outage_and_explicit_policy() {
        use Action::*;
        use Power::*;
        let mut config = example();
        let m = &mut config.shutdown;
        let start = Instant::now();
        for (initial, limit, dry, expected) in [
            (OnBattery, None, false, Idle),
            (Online, Some(15), false, Idle),
            (Calibrating, Some(15), false, Idle),
            (Unknown, Some(15), false, Idle),
            (OnBattery, Some(15), false, Shutdown),
            (LowBattery, Some(15), true, DryRun),
            (ForcedShutdown, Some(15), true, DryRun),
        ] {
            let mut rule = Rule::default();
            m.contact_loss_seconds = limit;
            m.dry_run = dry;
            rule.evaluate(m, &sample(initial).unwrap(), start);
            for t in [5, 10, 15] {
                let result = rule.evaluate(m, &Sample::default(), start + Duration::from_secs(t));
                let action = if expected == Idle || t == 15 {
                    expected
                } else {
                    Pending
                };
                assert_eq!(result.action, action, "{initial:?} at {t}");
            }
            rule.evaluate(m, &sample(Online).unwrap(), start + Duration::from_secs(20));
            assert_eq!(
                rule.evaluate(m, &Sample::default(), start + Duration::from_secs(40))
                    .action,
                Idle
            );
        }
    }

    #[tokio::test]
    async fn pause_before_dispatch_discards_decision() {
        let mut config = example();
        config.shutdown.dry_run = false;
        let mut rule = Rule::default();
        let sample = sample(Power::LowBattery).unwrap();
        let decision = rule.evaluate(&config.shutdown, &sample, Instant::now());
        assert_eq!(decision.action, Action::Shutdown);
        let live = Mutex::new(Live {
            sample,
            decision,
            checked: Some(SystemTime::now() - Duration::from_secs(30)),
            ..Default::default()
        });
        let result = attempt(
            &config,
            &live,
            Request {
                level: Urgency::LowBattery,
                acquired: SystemTime::now(),
            },
            || async { panic!("expired shutdown") },
        )
        .await;
        assert!(result.is_none());
        assert_eq!(live.lock().unwrap().decision(&config).action, Action::Idle);
    }

    #[tokio::test(start_paused = true)]
    async fn cleared_threshold_restarts_normal_delay() {
        let mut config = example();
        config.shutdown.dry_run = false;
        config.shutdown.delay_seconds = 5;
        let mut rule = Rule::default();
        let live = Mutex::new(Live::default());
        let dir = tempfile::tempdir().unwrap();
        let mut calls = 0;
        for (elapsed, battery, action) in [
            (0, 20., Action::Pending),
            (4, 40., Action::Idle),
            (1, 20., Action::Pending),
            (5, 20., Action::Sent),
        ] {
            sleep(Duration::from_secs(elapsed)).await;
            let mut reading = sample(Power::OnBattery).unwrap();
            reading.battery_percent = Some(battery);
            rule.apply(
                &config,
                dir.path(),
                &live,
                Ok(reading),
                SystemTime::now(),
                || async {
                    calls += 1;
                    Ok(())
                },
            )
            .await;
            assert_eq!(live.lock().unwrap().decision.action, action);
        }
        assert_eq!(calls, 1);
    }

    #[test]
    fn shutdown_command_can_only_target_this_pc() {
        let system = Path::new("System32");
        let forced = command(system, true);
        assert_eq!(
            forced.as_std().get_args().collect::<Vec<_>>(),
            ["/s", "/t", "0", "/f"]
        );
        let cmd = command(system, false);
        assert_eq!(cmd.as_std().get_program(), system.join("shutdown.exe"));
        assert_eq!(
            cmd.as_std().get_args().collect::<Vec<_>>(),
            ["/s", "/t", "0"]
        );
    }
}
