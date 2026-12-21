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

#[derive(Default)]
struct Rule {
    since: Option<Instant>,
    last_battery: Option<Instant>,
    pending: Option<Instant>,
    sent: Option<Urgency>,
    retry_at: Option<Instant>,
}

impl Rule {
    fn clear_timers(&mut self) {
        self.since = None;
        self.pending = None;
        self.last_battery = None;
    }

    fn evaluate(&mut self, rules: &Shutdown, state: &Sample, now: Instant) -> Decision {
        use Action::*;
        match state.power {
            Power::Online => {
                *self = Self::default();
                return Decision::default();
            }
            Power::Calibrating => {
                self.clear_timers();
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
                    now,
                    limit as f64 - now.duration_since(last).as_secs_f64(),
                );
            }
            Power::OnBattery | Power::LowBattery | Power::ForcedShutdown => {
                self.last_battery = Some(now);
            }
        }
        let level = Urgency::from(state.power);
        if self.sent.is_some_and(|sent| rules.force || sent >= level) {
            return Decision::action(Sent);
        }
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
        if !triggered {
            self.pending = None;
        }
        if level != Urgency::Normal {
            return self.request(rules, now, 0.0);
        }
        if !triggered {
            return Decision::default();
        }
        let left = rules.delay_seconds as f64
            - now
                .duration_since(*self.pending.get_or_insert(now))
                .as_secs_f64();
        self.request(rules, now, left)
    }

    fn request(&self, rules: &Shutdown, now: Instant, left: f64) -> Decision {
        if left > 0.0 {
            return Decision {
                action: Action::Pending,
                remaining_seconds: Some(left),
            };
        }
        if self.retry_at.is_some_and(|t| t > now) {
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
    confirmed: Option<SystemTime>,
    decision: Decision,
    checked: Option<SystemTime>,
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
        self.decision.clone()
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
                result = async { command.as_mut().unwrap().await }, if command.is_some() => {
                    command = None;
                    match result {
                        Some((level, result)) => rule.finish(dir, live, level, result),
                        None => {
                            rule.clear_timers();
                            *live.lock().unwrap() = Live::default();
                            log::record(dir, "Cancelled shutdown because the reading expired");
                        }
                    }
                }
                reading = &mut next => break reading,
            }
        };
        let acquired = SystemTime::now();
        wait = Duration::from_secs(config.poll_seconds);
        if matches!(&reading, Ok(s) if s.power == Power::Online) {
            command = None;
        }
        if let Some(level) = rule.observe(config, dir, live, reading, acquired, command.is_some()) {
            command = Some(Box::pin(attempt(config, live, level, &send)));
        }
    }
}

async fn attempt<F: Future<Output = CommandResult>>(
    config: &Config,
    live: &Mutex<Live>,
    level: Urgency,
    send: impl FnOnce() -> F,
) -> Option<(Urgency, CommandResult)> {
    if !live.lock().unwrap().fresh(config) {
        return None;
    }
    let result = timeout(COMMAND_TIMEOUT, send())
        .await
        .unwrap_or_else(|_| Err("command timed out".into()));
    Some((level, result))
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
    ) -> Option<Urgency> {
        let (sample, error) = match reading {
            Ok(sample) => (sample, None),
            Err(err) => (Sample::default(), Some(err)),
        };
        let mut state = live.lock().unwrap();
        if !state.fresh(config) {
            self.clear_timers();
        }
        if !state.confirmed.is_some_and(|at| fresh(at, config)) {
            // An isolated bad reply pauses normal decisions, but repeated
            // failed polls must not extend the last good reading's lifetime.
            self.since = None;
            self.pending = None;
        }
        if !fresh(acquired, config) {
            self.clear_timers();
            *state = Live::default();
            return None;
        }
        if sample.power != Power::Unknown {
            state.confirmed = Some(acquired);
        }
        if sample.power == Power::Online {
            state.shutdown_error = None;
        }
        let mut decision = self.evaluate(&config.shutdown, &sample, Instant::now());
        if running {
            decision = Decision::action(Action::Shutdown);
        }
        let launch = !running && decision.action == Action::Shutdown;
        let level = Urgency::from(sample.power);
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
        launch.then_some(level)
    }

    fn finish(&mut self, dir: &Path, live: &Mutex<Live>, level: Urgency, result: CommandResult) {
        let mut state = live.lock().unwrap();
        state.decision = Decision::action(match result {
            Ok(()) => {
                self.sent = Some(level);
                self.retry_at = None;
                state.shutdown_error = None;
                log::record(dir, "Shutdown command succeeded");
                Action::Sent
            }
            Err(err) => {
                self.retry_at = Some(Instant::now() + Duration::from_secs(30));
                log::record(dir, format_args!("Shutdown failed: {err}"));
                state.shutdown_error = Some(err);
                Action::LocalError
            }
        });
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
            if let Some(level) = self.observe(config, dir, live, reading, acquired, false) {
                let (level, result) = attempt(config, live, level, send).await.unwrap();
                self.finish(dir, live, level, result);
            }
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
        live.lock().unwrap().confirmed = Some(SystemTime::now() - Duration::from_secs(14));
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
    async fn accepted_unforced_requests_only_repeat_on_escalation() {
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
            rule.retry_at = Some(now + Duration::from_secs(30));
            assert_eq!(rule.evaluate(m, &sample, now).action, Action::LocalError);
            assert_eq!(
                rule.evaluate(m, &sample, now + Duration::from_secs(30))
                    .action,
                Action::Shutdown
            );
            rule.sent = Some(Urgency::from(power));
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
    async fn expired_sample_breaks_both_countdowns() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = example();
        config.shutdown.on_battery_seconds = Some(1);
        config.shutdown.delay_seconds = 3;
        config.shutdown.dry_run = false;
        let live = Mutex::new(Live::default());
        let mut rule = Rule::default();
        for (seconds, expected) in [(0, Action::Idle), (2, Action::Pending), (5, Action::Idle)] {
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
            let mut state = live.lock().unwrap();
            assert_eq!(state.decision.action, expected);
            if expected == Action::Pending {
                state.checked = Some(SystemTime::now() - Duration::from_secs(30));
            }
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
        let result = attempt(&config, &live, Urgency::LowBattery, || async {
            panic!("expired shutdown")
        })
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
