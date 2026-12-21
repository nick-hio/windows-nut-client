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

#[derive(Default)]
struct Rule {
    since: Option<Instant>,
    last_battery: Option<Instant>,
    pending: Option<Instant>,
    sent: bool,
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
                self.since = None;
                self.pending = None;
                let Some((limit, last)) = rules.contact_loss_seconds.zip(self.last_battery) else {
                    return Decision::default();
                };
                if self.sent {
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
        if self.sent {
            return Decision::action(Sent);
        }
        if matches!(state.power, Power::ForcedShutdown | Power::LowBattery) {
            self.pending = None;
            return self.request(rules, now, 0.0);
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
    decision: Decision,
    checked: Option<SystemTime>,
}

impl Live {
    fn fresh(&self, config: &Config) -> bool {
        self.checked
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age <= Duration::from_secs(config.poll_seconds + 8))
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
    let mut rule = Rule::default();
    loop {
        let reading = read(&config, &secrets).await;
        let acquired = SystemTime::now();
        rule.apply(&config, &dir, &live, reading, acquired, || {
            dispatch(config.shutdown.force, &dir)
        })
        .await;
        sleep(Duration::from_secs(config.poll_seconds)).await;
    }
}

impl Rule {
    async fn apply<F: Future<Output = Result<(), String>>>(
        &mut self,
        config: &Config,
        dir: &Path,
        live: &Mutex<Live>,
        reading: Reading,
        acquired: SystemTime,
        send: impl FnOnce() -> F,
    ) {
        let (sample, error) = match reading {
            Ok(sample) => (sample, None),
            Err(err) => (Sample::default(), Some(err)),
        };
        {
            let state = live.lock().unwrap();
            let changed = state.sample.power != sample.power || state.error != error;
            drop(state);
            if changed {
                log::record(
                    dir,
                    format_args!("UPS {:?} {}", sample.power, error.as_deref().unwrap_or("")),
                );
            }
            let mut state = live.lock().unwrap();
            if !state.fresh(config) {
                self.clear_timers();
            }
            state.checked = Some(acquired);
            if !state.fresh(config) {
                self.clear_timers();
                *state = Live::default();
                return;
            }
            state.decision = self.evaluate(&config.shutdown, &sample, Instant::now());
            state.sample = sample;
            state.error = error;
            if state.decision.action != Action::Shutdown {
                return;
            }
        }
        log::record(dir, "Local shutdown requested");
        self.send_if_fresh(config, dir, live, send).await;
    }

    async fn send_if_fresh<F: Future<Output = Result<(), String>>>(
        &mut self,
        config: &Config,
        dir: &Path,
        live: &Mutex<Live>,
        send: impl FnOnce() -> F,
    ) {
        if !live.lock().unwrap().fresh(config) {
            self.clear_timers();
            *live.lock().unwrap() = Live::default();
            log::record(dir, "Cancelled shutdown because the reading expired");
            return;
        }
        let result = timeout(COMMAND_TIMEOUT, send())
            .await
            .unwrap_or_else(|_| Err("command timed out".into()));
        let action = match result {
            Ok(()) => {
                self.sent = true;
                log::record(dir, "Shutdown command succeeded");
                Action::Sent
            }
            Err(err) => {
                self.retry_at = Some(Instant::now() + Duration::from_secs(30));
                log::record(dir, format_args!("Shutdown failed: {err}"));
                Action::LocalError
            }
        };
        live.lock().unwrap().decision.action = action;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse;

    fn example() -> Config {
        parse(include_str!("../config.example.yaml"), &Secrets::test()).unwrap()
    }

    #[test]
    fn thresholds_require_continuous_samples() {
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
        assert_eq!(check(15, OnBattery, None, None).action, Idle);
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
            rule.sent = true;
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
        let dir = tempfile::tempdir().unwrap();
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
        rule.send_if_fresh(&config, dir.path(), &live, || async {
            panic!("expired shutdown")
        })
        .await;
        assert_eq!(live.lock().unwrap().decision.action, Action::Idle);
        assert!(rule.last_battery.is_none());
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
